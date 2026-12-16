// SPDX-License-Identifier: MIT
// Copyright (c) 2024 reuben olinsky

//! Process management utilities

use std::process::Stdio;

use futures::FutureExt as _;

use crate::{
    ExecutionResult, ShellFd,
    openfiles::OpenFiles,
    processes::{ChildProcess, LaunchRequest, ProcessGroup},
    sys::commands::{self, CommandExt, CommandFdInjectionExt, CommandFgControlExt},
};

pub(crate) type ProcessId = i32;

/// Starts a native child process.
///
/// # Arguments
///
/// * `command` - The process to start.
pub(crate) fn spawn(command: LaunchRequest) -> std::io::Result<ChildProcess> {
    let process_group = command.process_group;
    // See `CreateOptions::kill_external_commands_on_drop` (false for ordinary shells).
    let kill_on_drop = command.kill_on_drop;

    // RavenBSD has no AF_UNIX socketpair yet, so `tokio::process` cannot initialize its
    // signal/reaper driver (PG-30). Use a std child and wait on the blocking pool instead; the
    // runtime still has its time and IO drivers.
    #[cfg(target_os = "ravenbsd")]
    {
        let mut child = compose_std_command(command)?.spawn()?;
        let pid = Some(child.id() as ProcessId);
        let pgid = match process_group {
            ProcessGroup::Inherit => None,
            ProcessGroup::Join(pgid) => Some(pgid),
            ProcessGroup::New { .. } | ProcessGroup::NewSession => pid,
        };
        if let ProcessGroup::New {
            take_foreground: true,
        } = process_group
            && let Some(pid) = pid
            && let Err(error) = crate::sys::terminal::move_to_foreground(pid)
        {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::other(format!(
                "failed to hand the terminal to the foreground job: {error}"
            )));
        }
        let _ = kill_on_drop;
        let exited = async move {
            loop {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        let output = std::process::Output {
                            status,
                            stdout: Vec::new(),
                            stderr: Vec::new(),
                        };
                        return Ok(ExecutionResult::from(output));
                    }
                    Ok(None) => {
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                    Err(error) => return Err(error),
                }
            }
        };
        return Ok(ChildProcess::from_future(exited).native_child(pid, pgid));
    }

    #[cfg(not(target_os = "ravenbsd"))]
    {
        let mut command = tokio::process::Command::from(compose_std_command(command)?);
        command.kill_on_drop(kill_on_drop);
        let child = command.spawn()?;

        #[expect(clippy::cast_possible_wrap)]
        let pid = child.id().map(|id| id as ProcessId);
        if pid.is_none() {
            tracing::warn!("could not retrieve pid for child process");
        }

        let pgid = match process_group {
            ProcessGroup::Inherit => None,
            ProcessGroup::Join(pgid) => Some(pgid),
            ProcessGroup::New { .. } | ProcessGroup::NewSession => pid,
        };

        let exited = child
            .wait_with_output()
            .map(|output| output.map(ExecutionResult::from));
        Ok(ChildProcess::from_future(exited).native_child(pid, pgid))
    }
}

/// Replaces the current process with a new one. Returns only if that fails, with
/// the reason why.
///
/// # Arguments
///
/// * `command` - The process to replace the current one with.
pub(crate) fn exec(command: LaunchRequest) -> std::io::Error {
    match compose_std_command(command) {
        Ok(command) => commands::exec(command),
        Err(err) => err,
    }
}

/// Composes the `std::process::Command` that starts a process.
fn compose_std_command(command: LaunchRequest) -> std::io::Result<std::process::Command> {
    let mut cmd = std::process::Command::new(command.program);

    // Override argv[0].
    // NOTE: Not supported on all platforms.
    cmd.arg0(command.argv0);
    cmd.args(command.args);
    cmd.current_dir(command.working_dir);
    cmd.env_clear();
    cmd.envs(command.env);

    // A closed standard stream gets the null device.
    // TODO(redirection): close it instead, as bash does (e.g., with a `pre_exec`
    // on Unix), so that the process fails to use it.
    let mut open_files = command.open_files;
    cmd.stdin(take_stdio(&mut open_files, OpenFiles::STDIN_FD)?);
    cmd.stdout(take_stdio(&mut open_files, OpenFiles::STDOUT_FD)?);
    cmd.stderr(take_stdio(&mut open_files, OpenFiles::STDERR_FD)?);

    cmd.inject_fds(open_files.iter_fds().map(|(fd, file)| (fd, file.clone())))
        .map_err(std::io::Error::other)?;

    // RavenBSD's std posix_spawn path carries POSIX_SPAWN_SETPGROUP, so the child enters its
    // requested process group before its first thread runs. Foreground handoff happens from the
    // parent after spawn because std has no pre_exec/fork path on this target.
    match command.process_group {
        ProcessGroup::Inherit => {}
        ProcessGroup::Join(pgid) => {
            cmd.process_group(pgid);
        }
        ProcessGroup::New { take_foreground } => {
            cmd.process_group(0);
            #[cfg(not(target_os = "ravenbsd"))]
            if take_foreground {
                cmd.take_foreground();
            }
            #[cfg(target_os = "ravenbsd")]
            let _ = take_foreground;
        }
        // setsid() makes a new process group too.
        ProcessGroup::NewSession => {
            #[cfg(not(target_os = "ravenbsd"))]
            cmd.lead_session();
        }
    }

    Ok(cmd)
}

/// Takes the file for standard stream `fd` out of `open_files`, for the process
/// to have as that stream.
///
/// On RavenBSD the login shell owns the console through the tty scheme, not through entries in
/// the shell fd table; getty does not duplicate the console onto explicit 0/1/2 descriptors in
/// `OpenFiles`. Falling back to `Stdio::null()` there opens `/dev/null`, which the release
/// vfsd currently mounts as a directory, so every external command fails with ENOTDIR. Inherit
/// the process descriptor instead: the console is already the login shell's stdin/stdout.
fn take_stdio(open_files: &mut OpenFiles, fd: ShellFd) -> std::io::Result<Stdio> {
    match open_files.remove_fd(fd) {
        Some(file) => commands::stdio_for(file),
        #[cfg(target_os = "ravenbsd")]
        None => Ok(Stdio::inherit()),
        #[cfg(not(target_os = "ravenbsd"))]
        None => Ok(Stdio::null()),
    }
}
