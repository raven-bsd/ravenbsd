// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The `nsswitch.conf` policy over the plain-file user databases.
//!
//! NetBSD `nsdispatch(3)` walks the configured source list in order and stops at the
//! first status whose configured action is `return`. The closed set has one source for
//! the user databases, `files`; every other source is [`Source::Skipped`] and is never
//! called. The last real file error is returned when no source matched, so a missing
//! `/etc/passwd` stays an error rather than becoming `not found`.

use alloc::vec::Vec;

use raven_libc_nss::{FileSource, Source, SourceList, Status, dispatch};

use crate::{Errno, FilesSource, Group, GroupSource, Passwd, PasswdSource};

/// A passwd/group source selected by the `nsswitch.conf` policy.
pub struct PolicySource<'a, F: FileSource + ?Sized = dyn FileSource + 'a> {
    files: FilesSource<'a, F>,
    order: SourceList,
}

impl<'a, F: FileSource + ?Sized> PolicySource<'a, F> {
    /// Create a policy source over `fs` with the effective `order`.
    #[must_use]
    pub const fn new(fs: &'a F, order: SourceList) -> Self {
        Self {
            files: FilesSource::new(fs),
            order,
        }
    }

    /// The effective source order.
    #[must_use]
    pub const fn order(&self) -> SourceList {
        self.order
    }

    fn dispatch<T>(
        &self,
        mut call: impl FnMut(&FilesSource<'a, F>) -> Result<Option<T>, Errno>,
    ) -> Result<Option<T>, Errno> {
        let mut found = None;
        let mut error = None;
        let status = dispatch(&self.order, |source| {
            if source != Source::Files {
                return Status::Unavail;
            }
            match call(&self.files) {
                Ok(Some(value)) => {
                    found = Some(value);
                    Status::Success
                }
                Ok(None) => Status::NotFound,
                Err(errno) => {
                    error = Some(errno);
                    Status::Unavail
                }
            }
        });
        match status {
            Status::Success => Ok(found),
            _ => match error {
                Some(errno) => Err(errno),
                None => Ok(None),
            },
        }
    }
}

impl<F: FileSource + ?Sized> PasswdSource for PolicySource<'_, F> {
    fn by_name(&self, name: &str) -> Result<Option<Passwd>, Errno> {
        self.dispatch(|files| PasswdSource::by_name(files, name))
    }

    fn by_uid(&self, uid: u32) -> Result<Option<Passwd>, Errno> {
        self.dispatch(|files| PasswdSource::by_uid(files, uid))
    }

    fn entries(&self) -> Result<Vec<Passwd>, Errno> {
        self.dispatch(|files| PasswdSource::entries(files).map(Some))
            .map(Option::unwrap_or_default)
    }
}

impl<F: FileSource + ?Sized> GroupSource for PolicySource<'_, F> {
    fn by_name(&self, name: &str) -> Result<Option<Group>, Errno> {
        self.dispatch(|files| GroupSource::by_name(files, name))
    }

    fn by_gid(&self, gid: u32) -> Result<Option<Group>, Errno> {
        self.dispatch(|files| GroupSource::by_gid(files, gid))
    }

    fn entries(&self) -> Result<Vec<Group>, Errno> {
        self.dispatch(|files| GroupSource::entries(files).map(Some))
            .map(Option::unwrap_or_default)
    }
}

#[cfg(test)]
#[path = "policy_ut.rs"]
mod tests;
