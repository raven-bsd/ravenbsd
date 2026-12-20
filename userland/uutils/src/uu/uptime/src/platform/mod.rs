// This file is part of the uutils coreutils package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.

//! Platform-specific pieces of `uptime`: the utmp-file operand (which only
//! exists where utmp files do) and the boot-time source for `--since`. The
//! shared control flow in `uptime.rs` only talks to the facade functions
//! re-exported here, which both submodules provide with identical
//! signatures; on Windows the utmp-file facades degenerate to
//! identity/`None`.

#[cfg(all(unix, not(target_os = "ravenbsd")))]
mod unix;
#[cfg(all(unix, not(target_os = "ravenbsd")))]
pub(crate) use unix::*;

#[cfg(target_os = "ravenbsd")]
mod ravenbsd {
    use clap::{ArgMatches, Command};
    use std::time::Duration;
    use uucore::error::UResult;
    use uucore::uptime::get_uptime;

    pub(crate) fn add_platform_args(cmd: Command) -> Command {
        cmd
    }

    pub(crate) fn maybe_uptime_from_file(_matches: &ArgMatches) -> Option<UResult<()>> {
        None
    }

    pub(crate) fn system_uptime() -> UResult<Duration> {
        get_uptime(None)
    }
}

#[cfg(target_os = "ravenbsd")]
pub(crate) use ravenbsd::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::*;
