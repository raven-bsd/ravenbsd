// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `getty`: print the console banner, retry the `login:` prompt, then start the session shell.
//!
//! The kernel has no `exec`, so the session is a small process chain: `getty` owns the `initfs`
//! grant from its service manifest and uses it to spawn `/bin/login` and then the shell named by
//! login policy. `login` verifies the password and exits 0; a nonzero status re-prompts instead of
//! ending the session. No process is setuid and no password is kept in this binary.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(target_os = "none")]
mod program {
    use alloc::string::String;
    use core::sync::atomic::{AtomicBool, Ordering};

    use login::tty::{Console, PtyPair, forward_console_to_pty, set_forward_stop};
    use login::{
        Autologin, PasswdEntry, Profile, parse_autologin, parse_passwd, parse_profile,
        parse_root_passwd,
    };
    use raven_abi::types::{Handle, prot};
    use raven_getty::{Account, LineRead, Session, SessionError, prompt_drawn, run_session};
    use raven_initfs::Initfs;
    use raven_proto_fs::{O_CREAT, O_TRUNC, O_WRONLY};
    use raven_rt::entry;
    use raven_rt::fs;
    use raven_rt::priority::{PRIO_PROCESS, setpriority};
    use raven_rt::proc;
    use raven_rt::spawn::{RtSys, SpawnError, SpawnFd, SpawnOptions, spawn_image_with_fdmap_cwd};

    /// Stack for the console-to-pty forwarder thread.
    const RELAY_STACK: usize = 16 * 1024;

    /// Set once the console-session milestone has been published.
    static CONSOLE_READY: AtomicBool = AtomicBool::new(false);

    /// Stop flag for the session's pty-to-console output relay.
    static OUTPUT_RELAY_STOP: AtomicBool = AtomicBool::new(false);

    /// Interactive priority for the console session.
    ///
    /// `svcd` demotes itself to background priority after the boot closure, so a getty that
    /// restarts after a logout inherits that value. The console session normalizes itself back
    /// to the default priority before it prompts; the background services keep the lower one.
    /// POSIX `setpriority` is the FreeBSD `login.conf` priority mechanism; failure is non-fatal
    /// and never blocks the login.
    const CONSOLE_NICE: i32 = 0;

    entry!(main);

    struct ConsoleSession {
        console: Console,
        initfs: Initfs<'static>,
        accounts: alloc::vec::Vec<PasswdEntry>,
    }

    impl Session for ConsoleSession {
        fn prepare_prompt(&mut self) -> Result<(), SessionError> {
            // Reassert the login terminal record and drop any latched interrupt/input from an
            // aborted attempt before printing the next prompt.
            let _ = self.console.reset_sane();
            self.console.flush();
            Ok(())
        }

        fn write(&mut self, bytes: &[u8]) -> Result<(), SessionError> {
            self.console.write(bytes).map_err(|_| SessionError)
        }

        fn read_line(&mut self) -> Result<LineRead, SessionError> {
            match self.console.read_line() {
                Ok(line) => Ok(LineRead::Line(line)),
                // Ctrl-C discards the pending username and returns to the login prompt without
                // treating the cancellation as a failed login attempt.
                Err(raven_abi::errno::Errno::EINTR) => {
                    self.console.flush();
                    Ok(LineRead::Cancelled)
                }
                Err(_) => Err(SessionError),
            }
        }

        fn run_login(&mut self, username: &str) -> Result<i32, SessionError> {
            let login_args = ["login", username];
            let login_env = [alloc::format!("USER={username}")];
            let login_env: alloc::vec::Vec<&str> = login_env.iter().map(String::as_str).collect();
            let options = SpawnOptions {
                args: &login_args,
                env: &login_env,
            };
            spawn_wait(&self.initfs, "/bin/login", &options, b"/")
        }

        fn enter_session(&mut self, account: &Account) -> Result<(), SessionError> {
            if account.uid == 0 && account.gid == 0 {
                return Ok(());
            }
            proc::setgroups(&[]).map_err(|_| SessionError)?;
            proc::setresgid(account.gid).map_err(|_| SessionError)?;
            proc::setresuid(account.uid).map_err(|_| SessionError)?;
            let installed = proc::credentials().map_err(|_| SessionError)?;
            if installed.uid != account.uid
                || installed.euid != account.uid
                || installed.gid != account.gid
                || installed.egid != account.gid
            {
                return Err(SessionError);
            }
            Ok(())
        }

        fn run_shell(
            &mut self,
            shell: &str,
            args: &[&str],
            env: &[&str],
            home: &str,
        ) -> Result<i32, SessionError> {
            let options = SpawnOptions { args, env };
            let cwd = home.as_bytes();
            // The console scheme reports an idle read as EAGAIN; give the shell a pty slave
            // whose read waits for the writer and forward console input into the master.
            let Ok(pair) = PtyPair::open() else {
                // A profile without the pty service keeps the pre-S211 direct console session
                // instead of failing to start the shell; say so on the console.
                raven_rt::console_eprintln!("getty: pty unavailable; console stdin is the session");
                return spawn_wait(&self.initfs, shell, &options, cwd);
            };
            // The session leader acquires the session pty as its controlling terminal, so the
            // shell and every program it starts resolve /dev/tty to the same terminal. This is
            // the donor `login_tty` order (setsid, TIOCSCTTY) with the session parent as the
            // leader; `posix_spawn` children stay in the parent session and inherit the ctty.
            if raven_rt::spawn::setsid().is_err()
                || raven_rt::spawn::ctty_set(pair.slave()).is_err()
            {
                raven_rt::console_eprintln!(
                    "getty: cannot make the session pty the controlling terminal"
                );
                return Err(SessionError);
            }
            // Size the session PTY to the inset, scaled text grid, not the physical scanout.
            // The shell redraws and wraps at the geometry actually shown on HDMI. Without a
            // framebuffer on another platform, use the conventional 80x24 text console size.
            let layout = raven_rt::sys::fb_info()
                .ok()
                .and_then(|info| raven_fb::present::ConsoleLayout::new(info.width, info.height));
            let (row, col, xpixel, ypixel) = match layout {
                Some(layout) => {
                    let cols = u16::try_from(layout.columns()).unwrap_or(u16::MAX).max(1);
                    let rows = u16::try_from(layout.rows()).unwrap_or(u16::MAX).max(1);
                    (
                        rows,
                        cols,
                        u16::try_from(layout.width * layout.scale).unwrap_or(u16::MAX),
                        u16::try_from(layout.height * layout.scale).unwrap_or(u16::MAX),
                    )
                }
                _ => (24, 80, 0, 0),
            };
            let _ = pair.set_winsize(row, col, xpixel, ypixel);
            // The session pty owns line editing and echo for the shell; a program that reads
            // `/dev/tty` disables it on the same terminal. The console is only the byte
            // transport, so it must be raw and echo-free: a canonical console would buffer
            // keys until Enter and the shell could not echo typed input as it arrives.
            let saved = match self.console.set_raw_mode() {
                Ok(saved) => saved,
                Err(error) => {
                    raven_rt::console_eprintln!(
                        "getty: cannot switch console to raw mode: {error:?}"
                    );
                    return Err(SessionError);
                }
            };
            let result = self.run_pty_shell(&pair, shell, &options, cwd);
            if let Err(error) = self.console.set_termios(&saved) {
                raven_rt::console_eprintln!("getty: cannot restore console termios: {error:?}");
            }
            result
        }

        fn account(&mut self, username: &str) -> Option<Account> {
            self.accounts
                .iter()
                .find(|entry| entry.name == username)
                .map(|entry| Account {
                    uid: entry.uid,
                    gid: entry.gid,
                    home: entry.home.clone(),
                    shell: entry.shell.clone(),
                })
        }
    }

    impl ConsoleSession {
        /// Run the session shell on `pair`; the caller owns the console echo state.
        fn run_pty_shell(
            &self,
            pair: &PtyPair,
            shell: &str,
            options: &SpawnOptions<'_>,
            cwd: &[u8],
        ) -> Result<i32, SessionError> {
            set_forward_stop(false);
            OUTPUT_RELAY_STOP.store(false, Ordering::SeqCst);
            let relay = match raven_rt::thread::spawn(
                forward_console_to_pty,
                pair.master().0 as usize,
                RELAY_STACK,
            ) {
                Ok(thread) => thread,
                Err(_) => {
                    raven_rt::console_eprintln!("getty: cannot start the console relay");
                    return Err(SessionError);
                }
            };
            let output = match raven_rt::thread::spawn(
                forward_pty_to_console,
                pair.master().0 as usize,
                RELAY_STACK,
            ) {
                Ok(thread) => thread,
                Err(_) => {
                    set_forward_stop(true);
                    let _ = relay.join();
                    raven_rt::console_eprintln!("getty: cannot start the session output relay");
                    return Err(SessionError);
                }
            };
            let process = match spawn_shell(&self.initfs, shell, options, cwd, pair.slave()) {
                Ok(process) => process,
                Err(error) => {
                    set_forward_stop(true);
                    OUTPUT_RELAY_STOP.store(true, Ordering::SeqCst);
                    let _ = relay.join();
                    let _ = output.join();
                    raven_rt::console_eprintln!("getty: cannot spawn session shell: {error:?}");
                    return Err(SessionError);
                }
            };
            let mut code = 0i32;
            let waited = RtSys.proc_wait(process, &mut code);
            let _ = raven_rt::handle_close(process);
            // Tell both relays to stop, but do not join them here. A dead session can still have
            // a deferred pty read whose kernel request keeps the open-file description alive,
            // so the output relay's blocked master read does not complete until the pair is
            // dropped; waiting for it would pin getty forever. Returning ends this getty process
            // (svcd starts a fresh one), which tears down any remaining relay thread before the
            // next login prompt; the stop flags keep an old console reader from draining input.
            set_forward_stop(true);
            OUTPUT_RELAY_STOP.store(true, Ordering::SeqCst);
            let _relay = relay;
            let _output = output;
            waited.map(|()| code).map_err(|_| SessionError)
        }
    }

    fn main(_args: raven_rt::Args) -> i32 {
        let profile = read_profile();
        let passwd = read_passwd();
        let mut accounts = parse_passwd(&passwd);
        for entry in &mut accounts {
            if entry.name == login::ROOT_USER {
                entry.shell = alloc::string::String::from(login::DEFAULT_SHELL);
            }
        }
        let shell = root_shell(&passwd).unwrap_or_else(|| profile.shell.clone());
        let autologin = read_autologin();
        let Ok(console) = Console::open() else {
            return 1;
        };
        // A previous getty may have exited while the console was raw (no ICRNL/ISIG/OPOST) or
        // with echo off. Restore the complete sane canonical record before the first prompt.
        let _ = console.reset_sane();
        let _ = console.set_echo(true);
        let Ok(initfs) = raven_rt::sys::map_initfs_metadata() else {
            return 1;
        };
        // Best effort: the console session outranks the optional boot services; a denied
        // priority change must never fail the login.
        let _ = setpriority(PRIO_PROCESS, 0, CONSOLE_NICE);
        let mut session = ConsoleSession {
            console,
            initfs,
            accounts,
        };
        run_session(&mut session, &profile, &shell, autologin.as_deref())
    }

    fn read_passwd() -> String {
        fs::read_to_vec("file:/etc/passwd")
            .ok()
            .and_then(|bytes| {
                core::str::from_utf8(&bytes)
                    .ok()
                    .map(alloc::string::String::from)
            })
            .unwrap_or_default()
    }

    fn root_shell(passwd: &str) -> Option<alloc::string::String> {
        parse_root_passwd(passwd).map(|entry| entry.shell)
    }

    fn read_autologin() -> Option<alloc::string::String> {
        let bytes = fs::read_to_vec("file:/etc/raven/autologin.toml").ok()?;
        let text = core::str::from_utf8(&bytes).ok()?;
        let Autologin { enabled, user } = parse_autologin(text);
        (enabled && !user.is_empty()).then_some(user)
    }

    fn read_profile() -> Profile {
        fs::read_to_vec("file:/etc/profile")
            .ok()
            .and_then(|bytes| core::str::from_utf8(&bytes).ok().map(parse_profile))
            .unwrap_or_default()
    }

    /// Spawn the session shell with the controlling terminal on child fds 0, 1 and 2.
    ///
    /// The initfs carries the shell in a boot image; after a root pivot it lives on the
    /// mounted root, so the K176 file-server fallback reads the image and keeps the fd map.
    fn spawn_shell(
        initfs: &Initfs<'_>,
        path: &str,
        options: &SpawnOptions<'_>,
        cwd: &[u8],
        terminal: Handle,
    ) -> Result<Handle, SpawnError> {
        let meta: alloc::vec::Vec<SpawnFd> = raven_getty::session_terminal_fds()
            .iter()
            .map(|&fd| SpawnFd {
                fd,
                handle: terminal.0,
                kind: 2, // OfdKind::Tty: getty hands the session a pty slave
                status: 2,
                event: 0,
            })
            .collect();
        spawn_path(initfs, path, options, cwd, &meta)
    }

    /// Spawn from the verified initfs, or from the mounted root after the root pivot.
    ///
    /// The bootstrap initfs does not carry `login` or the session shell after the pivot
    /// (`raven_rt::spawn::spawn` K176 behaviour). `spawn_verified` reports `NotFound` for those
    /// paths, so fall back to the file-server image exactly as the shell spawn does.
    fn spawn_path(
        initfs: &Initfs<'_>,
        path: &str,
        options: &SpawnOptions<'_>,
        cwd: &[u8],
        fdmap: &[SpawnFd],
    ) -> Result<Handle, SpawnError> {
        match spawn_verified(initfs, path, options, cwd, fdmap) {
            Ok(child) => Ok(child),
            Err(SpawnError::NotFound) => {
                let image = raven_rt::spawn::read_file_image(path)?;
                spawn_image_with_fdmap_cwd(
                    &image,
                    path,
                    options,
                    cwd,
                    fdmap,
                    &mut raven_rt::spawn::NamedSys::new(path, options),
                )
            }
            Err(error) => Err(error),
        }
    }

    /// Spawn `path` from verified initfs subranges with inherited descriptors.
    ///
    /// The metadata view locates the image, interpreter and libc offsets without mapping the
    /// archive. The mapped subranges are used only to plan the ELF; the child maps its segments
    /// zero-copy from the same verified offsets and keeps the pty fd map and dynamic
    /// interpreter.
    fn spawn_verified(
        initfs: &Initfs<'_>,
        path: &str,
        options: &SpawnOptions<'_>,
        cwd: &[u8],
        fdmap: &[SpawnFd],
    ) -> Result<Handle, SpawnError> {
        let entry = initfs.find_metadata(path).ok_or(SpawnError::NotFound)?;
        let libc = initfs
            .find_metadata("/lib/libc.so.1")
            .map(|entry| entry.data_offset);
        with_initfs_range(entry.data_offset, entry.data_len, |image| {
            match raven_rt::spawn::interpreter_path(image)? {
                Some(interpreter_path) => {
                    let interpreter = initfs
                        .find_metadata(interpreter_path)
                        .ok_or(SpawnError::NotFound)?;
                    with_initfs_range(interpreter.data_offset, interpreter.data_len, |data| {
                        let mut sys = raven_rt::spawn::NamedSys::new(path, options);
                        raven_rt::spawn::spawn_initfs_image_with(
                            image,
                            entry.data_offset,
                            Some((data, interpreter.data_offset)),
                            libc,
                            path,
                            options,
                            cwd,
                            fdmap,
                            &mut sys,
                        )
                    })?
                }
                None => {
                    let mut sys = raven_rt::spawn::NamedSys::new(path, options);
                    raven_rt::spawn::spawn_initfs_image_with(
                        image,
                        entry.data_offset,
                        None,
                        libc,
                        path,
                        options,
                        cwd,
                        fdmap,
                        &mut sys,
                    )
                }
            }
        })?
    }

    /// Map one verified initfs range for the duration of `read`.
    fn with_initfs_range<T>(
        offset: u64,
        len: u64,
        read: impl FnOnce(&[u8]) -> T,
    ) -> Result<T, SpawnError> {
        let offset = usize::try_from(offset)
            .map_err(|_| SpawnError::Sys(raven_abi::errno::Errno::EINVAL))?;
        let len =
            usize::try_from(len).map_err(|_| SpawnError::Sys(raven_abi::errno::Errno::EINVAL))?;
        raven_rt::sys::with_initfs_subrange(offset, len, prot::READ, read).map_err(SpawnError::Sys)
    }

    /// Copy bytes written to the session pty back to the console.
    ///
    /// The shell's stdin/stdout/stderr and `/dev/tty` use the same session terminal.
    /// Its output arrives on the master; getty forwards it to the console and observes
    /// the actual shell prompt before publishing readiness.
    /// Publish the console-session milestone once.
    ///
    /// A failed write is not fatal: `svcd` falls back to its bounded deadline and still starts
    /// the background services.
    fn publish_console_ready() {
        if CONSOLE_READY.swap(true, Ordering::AcqRel) {
            return;
        }
        let flags = O_WRONLY | O_CREAT | O_TRUNC;
        if let Ok(mut file) = fs::open(raven_getty::CONSOLE_READY_PATH, flags) {
            let _ = file.write(b"1\n");
            let _ = file.close();
        }
    }

    fn forward_pty_to_console(argument: usize) {
        let Ok(raw) = u32::try_from(argument) else {
            return;
        };
        let Ok(console) = Console::open() else {
            return;
        };
        let master = Handle(raw);
        // Read a full console write (the kernel DEBUG_WRITE/consd burst is 4 KiB) so one
        // shell repaint reaches the framebuffer renderer in a single chunk instead of being
        // cleared and redrawn across two UART-blocked writes.
        let mut buffer = [0u8; 4096];
        // Only the last few bytes matter for the prompt marker.
        let mut tail = alloc::vec::Vec::new();
        loop {
            match raven_rt::sys::read(master, &mut buffer) {
                Ok(0) => return,
                Ok(count) => {
                    let Some(chunk) = buffer.get(..count) else {
                        return;
                    };
                    if console.write(chunk).is_err() {
                        return;
                    }
                    tail.extend_from_slice(chunk);
                    if tail.len() > 64 {
                        let excess = tail.len() - 64;
                        tail.drain(..excess);
                    }
                    if prompt_drawn(&tail) {
                        publish_console_ready();
                    }
                }
                Err(raven_abi::errno::Errno::EAGAIN) => {
                    if OUTPUT_RELAY_STOP.load(Ordering::SeqCst) {
                        return;
                    }
                    let _ = raven_rt::nanosleep(10_000_000);
                }
                Err(raven_abi::errno::Errno::EINTR) => {}
                Err(_) => return,
            }
        }
    }

    fn spawn_wait(
        initfs: &Initfs<'_>,
        path: &str,
        options: &SpawnOptions<'_>,
        cwd: &[u8],
    ) -> Result<i32, SessionError> {
        let process = spawn_path(initfs, path, options, cwd, &[]).map_err(|_| SessionError)?;
        let mut code = 0i32;
        let waited = RtSys.proc_wait(process, &mut code);
        let _ = raven_rt::handle_close(process);
        waited.map(|()| code).map_err(|_| SessionError)
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
