// SPDX-License-Identifier: MIT
// Copyright (c) 2024 reuben olinsky

//! Executor used by the interactive shell.

pub(crate) fn builder() -> tokio::runtime::Builder {
    // Interactive input can block the caller in a terminal read. Native
    // background jobs must keep an executor worker while the caller waits.
    #[cfg(any(unix, windows))]
    {
        tokio::runtime::Builder::new_multi_thread()
    }
    #[cfg(not(any(unix, windows)))]
    {
        tokio::runtime::Builder::new_current_thread()
    }
}
