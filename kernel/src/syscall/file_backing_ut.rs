// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host-side checks for the `FILE_BACKING_CTL` glue.

use super::*;

#[test]
fn selector_and_record_sizes_match_the_shared_model() {
    assert_eq!(FILE_BACKING_CTL, 0x101);
    assert_eq!(
        FILE_BACKING_CTL,
        raven_pager::file_backing_ctl::FILE_BACKING_CTL as usize
    );
    assert_eq!(CTL_REGISTER, raven_pager::file_backing_ctl::CTL_REGISTER);
    assert_eq!(CTL_GRANT, raven_pager::file_backing_ctl::CTL_GRANT);
    assert_eq!(
        CTL_PAGE_BYTES,
        raven_pager::file_backing_ctl::CTL_PAGE_BYTES
    );
    assert_eq!(PAGE_BYTES_LEN, 40);
}

#[test]
fn control_errors_map_to_the_native_errno_contract() {
    assert_eq!(ctl_errno(CtlError::BadVersion), Errno::EINVAL);
    assert_eq!(ctl_errno(CtlError::Overflow), Errno::EOVERFLOW);
    assert_eq!(ctl_errno(CtlError::Stale), Errno::ESTALE);
    assert_eq!(ctl_errno(CtlError::Draining), Errno::EAGAIN);
    assert_eq!(ctl_errno(CtlError::Removed), Errno::ENODEV);
    assert_eq!(ctl_errno(CtlError::WrongLease), Errno::EPERM);
    assert_eq!(ctl_errno(CtlError::Busy), Errno::EBUSY);
    assert_eq!(ctl_errno(CtlError::TextBusy), Errno::ETXTBSY);
}
