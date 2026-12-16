// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The RavenBSD `doas` utility.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(target_os = "none")]
mod program {
    use alloc::format;
    use alloc::string::{String, ToString};
    use alloc::vec::Vec;

    use raven_rt::entry;
    use raven_rt::proc;
    use raven_rt::spawn::{
        NamedSys, RtSys, SpawnFd, SpawnOptions, read_file_image, spawn_image_with_fdmap,
    };
    use raven_userdb::rt::RtIo;
    use raven_userdb::store::{Paths, load};

    entry!(main);

    fn main(args: raven_rt::Args) -> i32 {
        let raw: Vec<&str> = args.iter().skip(1).collect();
        let options = match doas::parse_args(raw.iter().copied()) {
            Ok(options) => options,
            Err(_) => {
                raven_rt::eprintln!("{}", doas::usage());
                return 2;
            }
        };
        match run(&args, &options) {
            Ok(code) => code,
            Err(message) => {
                raven_rt::eprintln!("doas: {message}");
                1
            }
        }
    }

    fn run(args: &raven_rt::Args, options: &doas::Options<'_>) -> Result<i32, String> {
        let credentials = proc::credentials().map_err(|error| error.description().to_string())?;
        if credentials.euid != 0 {
            return Err("must be installed setuid root".to_string());
        }
        let mut io = RtIo;
        let database = load(&mut io, &Paths::system()).map_err(|error| error.to_string())?;
        let caller = database
            .user_by_uid(credentials.uid)
            .ok_or_else(|| "no passwd record for the caller".to_string())?;
        let policy = raven_rt::fs::read_to_vec("file:/etc/doas.conf")
            .map_err(|error| format!("/etc/doas.conf: {}", error.description()))?;
        let policy =
            core::str::from_utf8(&policy).map_err(|_| "invalid /etc/doas.conf".to_string())?;
        if credentials.uid != 0 && !doas::permitted(policy, &caller.name) {
            return Err("not permitted".to_string());
        }
        if credentials.uid != 0 {
            if options.non_interactive {
                return Err("password authentication required".to_string());
            }
            let shadow = database
                .shadow_by_name(&caller.name)
                .ok_or_else(|| "caller has no shadow record".to_string())?;
            if shadow.is_locked() {
                return Err("caller account is locked".to_string());
            }
            let password = raven_rt::session::read_password("Password: ")
                .map_err(|error| error.description().to_string())?;
            if !raven_auth::verify_password(&password, &shadow.hash) {
                return Err("incorrect password".to_string());
            }
        }
        let target = database
            .user("root")
            .ok_or_else(|| "root account is missing".to_string())?;
        proc::setgroups(&[target.gid])
            .map_err(|error| format!("setgroups: {}", error.description()))?;
        proc::setresgid(target.gid).map_err(|error| format!("setgid: {}", error.description()))?;
        proc::setresuid(target.uid).map_err(|error| format!("setuid: {}", error.description()))?;
        let installed = proc::credentials().map_err(|error| error.description().to_string())?;
        if installed.euid != 0 || installed.egid != 0 {
            return Err("credential switch did not take effect".to_string());
        }
        let command = resolve(args, options.command[0])?;
        let image = read_file_image(&command).map_err(|_| format!("{command}: cannot execute"))?;
        let mut command_argv: Vec<&str> = Vec::with_capacity(options.command.len());
        command_argv.push(&command);
        command_argv.extend(options.command.iter().skip(1).copied());
        let mut environment: Vec<String> = alloc::vec![
            format!("HOME={}", target.home),
            format!("USER={}", target.name),
            format!("LOGNAME={}", target.name),
            format!("PATH=/bin:/sbin:/usr/bin:/usr/sbin"),
            String::from("PWD=/"),
        ];
        if let Some(term) = args.env_get("TERM") {
            environment.push(format!("TERM={term}"));
        }
        let environment: Vec<&str> = environment.iter().map(String::as_str).collect();
        let spawn_options = SpawnOptions {
            args: &command_argv,
            env: &environment,
        };
        let mut fdmap: Vec<SpawnFd> = Vec::new();
        for fd in [0i32, 1, 2] {
            if let Ok(Some(entry)) = raven_rt::stdio::inherited_fd(fd) {
                fdmap.push(SpawnFd {
                    fd,
                    handle: entry.handle.0,
                    kind: entry.kind,
                    status: entry.status,
                    event: entry.event.map_or(0, |handle| handle.0),
                });
            }
        }
        let mut named = NamedSys::new(&command, &spawn_options);
        let child = spawn_image_with_fdmap(&image, &command, &spawn_options, &fdmap, &mut named)
            .map_err(|_| format!("{command}: cannot start command"))?;
        let mut code = 1;
        RtSys
            .proc_wait(child, &mut code)
            .map_err(|error| error.description().to_string())?;
        Ok(code)
    }

    fn resolve(args: &raven_rt::Args, command: &str) -> Result<String, String> {
        if command.contains('/') {
            return Ok(command.to_string());
        }
        let path = args
            .env_get("PATH")
            .unwrap_or("/bin:/sbin:/usr/bin:/usr/sbin");
        for directory in path.split(':') {
            if directory.is_empty() {
                continue;
            }
            let candidate = format!("{}/{}", directory.trim_end_matches('/'), command);
            if raven_rt::fs::stat(&candidate).is_ok() {
                return Ok(candidate);
            }
        }
        Err(format!("{command}: command not found"))
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
