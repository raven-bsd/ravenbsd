// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
use super::*;

use raven_libc_abi::fcntl::{O_APPEND, O_DSYNC, O_SYNC};
use raven_libc_abi::signal::{SIGEV_THREAD, SIGRTMAX};

#[test]
fn constants_match_the_header() {
    assert_eq!(AIO_CANCELED, 0);
    assert_eq!(AIO_NOTCANCELED, 1);
    assert_eq!(AIO_ALLDONE, 2);
    assert_eq!(LIO_READ, 0);
    assert_eq!(LIO_WRITE, 1);
    assert_eq!(LIO_NOP, 2);
    assert_eq!(LIO_WAIT, 0);
    assert_eq!(LIO_NOWAIT, 1);
}

#[test]
fn ai_o_is_never_reported_as_queued() {
    assert_eq!(unsupported(), crate::consts::ENOSYS);
}

#[test]
fn counts_modes_and_opcodes_are_validated() {
    assert!(validate_count(0).is_ok());
    assert!(validate_count(4).is_ok());
    assert_eq!(validate_count(-1), Err(crate::consts::EINVAL));

    assert!(validate_opcode(LIO_READ).is_ok());
    assert!(validate_opcode(LIO_WRITE).is_ok());
    assert!(validate_opcode(LIO_NOP).is_ok());
    assert_eq!(validate_opcode(9), Err(crate::consts::EINVAL));

    assert!(validate_mode(LIO_WAIT).is_ok());
    assert!(validate_mode(LIO_NOWAIT).is_ok());
    assert_eq!(validate_mode(7), Err(crate::consts::EINVAL));
}

#[test]
fn transfer_limits_match_the_freebsd_submission_contract() {
    assert!(validate_nbytes(0).is_ok());
    assert!(validate_nbytes(isize::MAX as usize).is_ok());
    assert_eq!(validate_nbytes(usize::MAX), Err(crate::consts::EINVAL));

    assert!(validate_buffer(true, 0).is_ok());
    assert_eq!(validate_buffer(true, 1), Err(crate::consts::EFAULT));
    assert!(validate_buffer(false, 1).is_ok());

    assert!(validate_offset(LIO_READ, 0).is_ok());
    assert_eq!(validate_offset(LIO_READ, -1), Err(crate::consts::EINVAL));
    assert_eq!(validate_offset(LIO_WRITE, -1), Err(crate::consts::EINVAL));
    assert!(validate_offset(LIO_NOP, -1).is_ok());
}

#[test]
fn fsync_notification_and_signal_words_are_validated() {
    assert!(validate_fsync_op(O_SYNC).is_ok());
    assert!(validate_fsync_op(O_DSYNC).is_ok());
    assert_eq!(validate_fsync_op(0), Err(crate::consts::EINVAL));
    assert_eq!(validate_fsync_op(O_APPEND), Err(crate::consts::EINVAL));

    assert!(validate_notify(SIGEV_NONE).is_ok());
    assert!(validate_notify(SIGEV_SIGNAL).is_ok());
    assert_eq!(validate_notify(SIGEV_THREAD), Err(crate::consts::EINVAL));

    assert!(validate_signal(1).is_ok());
    assert!(validate_signal(SIGRTMAX).is_ok());
    assert_eq!(validate_signal(0), Err(crate::consts::EINVAL));
    assert_eq!(validate_signal(i32::MAX), Err(crate::consts::EINVAL));
}

#[test]
fn cancellation_scan_maps_to_the_posix_answer() {
    assert_eq!(cancel_code(true, false), AIO_CANCELED);
    assert_eq!(cancel_code(false, true), AIO_NOTCANCELED);
    assert_eq!(cancel_code(true, true), AIO_NOTCANCELED);
    assert_eq!(cancel_code(false, false), AIO_ALLDONE);
}

#[test]
fn sigevent_words_decode_at_the_public_offsets() {
    let event = Sigevent {
        bytes: [
            0x1234,
            (15u64) | ((SIGEV_SIGNAL as u64) << 32),
            0,
            0,
            0,
            0,
            0,
            0,
        ],
    };
    assert_eq!(event_notify(&event), SIGEV_SIGNAL);
    assert_eq!(event_signo(&event), 15);
    assert_eq!(event_value(&event).bytes, [0x1234]);
}

#[test]
fn control_block_matches_the_generated_abi_record() {
    assert_eq!(
        core::mem::size_of::<ControlBlock>(),
        core::mem::size_of::<raven_libc_abi::structs::Aiocb>()
    );
    assert_eq!(
        core::mem::align_of::<ControlBlock>(),
        core::mem::align_of::<raven_libc_abi::structs::Aiocb>()
    );
}
