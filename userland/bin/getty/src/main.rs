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

    use login::tty::{Console, PtyPair, forward_console_to_pty};
    use login::{
        Autologin, PasswdEntry, Profile, parse_autologin, parse_passwd, parse_profile,
        parse_root_passwd,
    };
    use raven_abi::types::{Handle, prot};
    use raven_getty::{Account, Session, SessionError, run_session};
    use raven_initfs::Initfs;
    use raven_proto_fs::{O_CREAT, O_TRUNC, O_WRONLY};
    use raven_rt::entry;
    use raven_rt::fs;
    use raven_rt::priority::{PRIO_PROCESS, setpriority};
    use raven_rt::spawn::{RtSys, SpawnError, SpawnFd, SpawnOptions, spawn_image_with_fdmap};

    /// Stack for the console-to-pty forwarder thread.
    const RELAY_STACK: usize = 16 * 1024;

    /// Set once the console-session milestone has been published.
    static CONSOLE_READY: AtomicBool = AtomicBool::new(false);

    /// The final prompt marker of the plain console session (root and non-root).
    ///
    /// `docs/bobtheshell-prompt.md` defines `raven# ` / `raven$ ` as the stable plain prompt;
    /// `getty` sets `RAVEN_PROMPT=plain` for the session, so the relay can treat the marker as
    /// the end of the shell startup.
    const SESSION_PROMPT: &[u8] = b"raven# ";
    const SESSION_PROMPT_USER: &[u8] = b"raven$ ";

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
        default_shell: String,
        shell_image: Option<alloc::vec::Vec<u8>>,
    }

    impl Session for ConsoleSession {
        fn write(&mut self, bytes: &[u8]) -> Result<(), SessionError> {
            self.console.write(bytes).map_err(|_| SessionError)
        }

        fn read_line(&mut self) -> Result<String, SessionError> {
            self.console.read_line().map_err(|_| SessionError)
        }

        fn run_login(&mut self, username: &str) -> Result<i32, SessionError> {
            let login_args = ["login", username];
            let login_env = [alloc::format!("USER={username}")];
            let login_env: alloc::vec::Vec<&str> = login_env.iter().map(String::as_str).collect();
            let options = SpawnOptions {
                args: &login_args,
                env: &login_env,
            };
            spawn_wait(&self.initfs, "/bin/login", &options)
        }

        fn run_shell(
            &mut self,
            shell: &str,
            args: &[&str],
            env: &[&str],
        ) -> Result<i32, SessionError> {
            let options = SpawnOptions { args, env };
            // The console scheme reports an idle read as EAGAIN; give the shell a pty slave
            // whose read waits for the writer and forward console input into the master.
            let Ok(pair) = PtyPair::open() else {
                // A profile without the pty service keeps the pre-S211 direct console session
                // instead of failing to start the shell; say so on the console.
                raven_rt::eprintln!("getty: pty unavailable; console stdin is the session");
                let process = self
                    .spawn_session(shell, &options, None)
                    .map_err(|_| SessionError)?;
                return wait_child(process);
            };
            // The session leader acquires the session pty as its controlling terminal, so the
            // shell and every program it starts resolve /dev/tty to the same terminal. This is
            // the donor `login_tty` order (setsid, TIOCSCTTY) with the session parent as the
            // leader; `posix_spawn` children stay in the parent session and inherit the ctty.
            if raven_rt::spawn::setsid().is_err()
                || raven_rt::spawn::ctty_set(pair.slave()).is_err()
            {
                raven_rt::eprintln!("getty: cannot make the session pty the controlling terminal");
                return Err(SessionError);
            }
            // The session pty owns echo for the shell; a program that reads `/dev/tty`
            // disables it on the same terminal. The console is only the byte transport, so its
            // own echo must stay off or a password typed at `doas` would be printed by consd.
            self.console.set_echo(false);
            let result = self.run_pty_shell(&pair, shell, &options);
            self.console.set_echo(true);
            result
        }

        fn account(&mut self, username: &str) -> Option<Account> {
            self.accounts
                .iter()
                .find(|entry| entry.name == username)
                .map(|entry| Account {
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
        ) -> Result<i32, SessionError> {
            let relay = raven_rt::thread::spawn(
                forward_console_to_pty,
                pair.master().0 as usize,
                RELAY_STACK,
            );
            if relay.is_err() {
                raven_rt::eprintln!("getty: cannot start the console relay");
                return Err(SessionError);
            }
            let output = raven_rt::thread::spawn(
                forward_pty_to_console,
                pair.master().0 as usize,
                RELAY_STACK,
            );
            if output.is_err() {
                raven_rt::eprintln!("getty: cannot start the session output relay");
                return Err(SessionError);
            }
            let process = self
                .spawn_session(shell, options, Some(pair.slave()))
                .map_err(|_| SessionError)?;
            // `pair`, `relay` and `output` stay alive until the shell has exited.
            wait_child(process)
        }

        /// Spawn `path` with the session descriptors, reusing the preloaded shell image.
        ///
        /// The default shell was read before the password prompt. A session that logs in with
        /// that shell spawns the retained image; any other login policy path takes the normal
        /// initfs/root-image path.
        fn spawn_session(
            &self,
            path: &str,
            options: &SpawnOptions<'_>,
            stdin: Option<Handle>,
        ) -> Result<Handle, SpawnError> {
            let meta = stdin.map(|stdin| {
                [SpawnFd {
                    fd: 0,
                    handle: stdin.0,
                    kind: 2, // OfdKind::Tty: getty hands the session a pty slave
                    status: 2,
                    event: 0,
                }]
            });
            let fdmap: &[SpawnFd] = match &meta {
                Some(meta) => meta,
                None => &[],
            };
            if path == self.default_shell
                && let Some(image) = self.shell_image.as_deref()
            {
                return spawn_image_with_fdmap(image, path, options, fdmap, &mut RtSys);
            }
            spawn_path(&self.initfs, path, options, fdmap)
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
        // Preload the default session shell before the password prompt. On the release root the
        // shell is a multi-megabyte dynamic image on UFS; reading it while the console is still
        // at `login:` keeps that cold I/O out of the password-to-prompt leg. A missing image is
        // not fatal: the spawn path reopens it and reports its own error.
        let shell_image = raven_rt::spawn::read_file_image(&shell).ok();
        let autologin = read_autologin();
        let Ok(console) = Console::open() else {
            return 1;
        };
        // A previous getty may have exited with the console echo off; restore the prompt state
        // before the first `login:` read, then the session pty owns echo while the shell runs.
        console.set_echo(true);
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
            default_shell: shell.clone(),
            shell_image,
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

    /// Wait for a spawned child and return its exit status.
    fn wait_child(process: Handle) -> Result<i32, SessionError> {
        let mut code = 0i32;
        let waited = RtSys.proc_wait(process, &mut code);
        let _ = raven_rt::handle_close(process);
        waited.map(|()| code).map_err(|_| SessionError)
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
        fdmap: &[SpawnFd],
    ) -> Result<Handle, SpawnError> {
        match spawn_verified(initfs, path, options, fdmap) {
            Ok(child) => Ok(child),
            Err(SpawnError::NotFound) => {
                let image = raven_rt::spawn::read_file_image(path)?;
                spawn_image_with_fdmap(&image, path, options, fdmap, &mut RtSys)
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
                        let mut sys = RtSys;
                        raven_rt::spawn::spawn_initfs_image_with(
                            image,
                            entry.data_offset,
                            Some((data, interpreter.data_offset)),
                            libc,
                            path,
                            options,
                            b"/",
                            fdmap,
                            &mut sys,
                        )
                    })?
                }
                None => {
                    let mut sys = RtSys;
                    raven_rt::spawn::spawn_initfs_image_with(
                        image,
                        entry.data_offset,
                        None,
                        libc,
                        path,
                        options,
                        b"/",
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
    /// The shell's stdout and stderr are the console, but a program that opens `/dev/tty`
    /// (OpenDoas) writes its prompt and diagnostics to the session terminal. The pty slave's
    /// output arrives on the master; getty owns the pair, so it forwards it to the console.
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

    /// Whether `tail` ends with one of the stable plain-prompt markers.
    fn prompt_drawn(tail: &[u8]) -> bool {
        [SESSION_PROMPT, SESSION_PROMPT_USER]
            .iter()
            .any(|marker| tail.windows(marker.len()).any(|window| window == *marker))
    }

    fn forward_pty_to_console(argument: usize) {
        let Ok(raw) = u32::try_from(argument) else {
            return;
        };
        let Ok(console) = Console::open() else {
            return;
        };
        let master = Handle(raw);
        let mut buffer = [0u8; 256];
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
                    if tail.len() > 32 {
                        let excess = tail.len() - 32;
                        tail.drain(..excess);
                    }
                    if prompt_drawn(&tail) {
                        publish_console_ready();
                    }
                }
                Err(raven_abi::errno::Errno::EAGAIN) => {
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
    ) -> Result<i32, SessionError> {
        let process = spawn_path(initfs, path, options, &[]).map_err(|_| SessionError)?;
        wait_child(process)
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
