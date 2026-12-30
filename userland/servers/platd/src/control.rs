// SPDX-License-Identifier: BSD-3-Clause
use core::sync::atomic::{AtomicU32, Ordering};
use raven_abi::errno::Errno;

pub(super) const IDLE: u32 = 0;
pub(super) const CANCEL: u32 = 6;
pub(super) const STARTING: u32 = 7;
pub(super) const OFFLINE: u32 = 8;
pub(super) const RECOVERY_TEST: u32 = 12;
pub(super) const HOST: u32 = 13;
// Fastest tested rate without new playback underruns during Ethernet load.
pub(super) const OPERATING_RATE: u32 = 921_600;

pub(super) fn fallback(rate: u32) -> u32 {
    if rate > OPERATING_RATE {
        OPERATING_RATE
    } else if rate > 230_400 {
        230_400
    } else {
        115_200
    }
}
pub(super) static JOB: AtomicU32 = AtomicU32::new(OFFLINE);

pub(super) fn request(data: &[u8]) -> Result<(), Errno> {
    let op = u32::from_le_bytes(data.try_into().map_err(|_| Errno::EINVAL)?);
    if JOB.load(Ordering::Acquire) == HOST {
        return Err(Errno::EBUSY);
    }
    match op {
        1..=5 | 9..=11 | RECOVERY_TEST | 115200 | 230400 | 460800 | 921600 | 1500000 => JOB
            .compare_exchange(IDLE, op, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|s| {
                if s == OFFLINE {
                    Errno::ENODEV
                } else {
                    Errno::EBUSY
                }
            })?,
        CANCEL => JOB
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |v| {
                matches!(v, 1..=5 | 10 | 11).then_some(CANCEL)
            })
            .map_err(|_| Errno::EINVAL)?,
        _ => return Err(Errno::EINVAL),
    };
    Ok(())
}

#[test]
fn failed_transition_returns_to_verified_lower_rates() {
    assert_eq!(fallback(1_500_000), OPERATING_RATE);
    assert_eq!(fallback(OPERATING_RATE), 230_400);
    assert_eq!(fallback(230_400), 115_200);
}

#[test]
fn cancel_requires_worker_ack_before_restart() {
    let submit = |n: u32| request(&n.to_le_bytes());
    assert_eq!(submit(2), Err(Errno::ENODEV));
    JOB.store(STARTING, Ordering::Release);
    assert_eq!(submit(3), Err(Errno::EBUSY));
    JOB.store(IDLE, Ordering::Release);
    for scan in [2, 3, 4, 1, 1] {
        submit(scan).unwrap();
        assert_eq!(submit(921600), Err(Errno::EBUSY));
        submit(CANCEL).unwrap();
        assert_eq!(submit(scan), Err(Errno::EBUSY));
        assert_eq!(JOB.swap(IDLE, Ordering::AcqRel), CANCEL);
    }
    assert_eq!(submit(3000000), Err(Errno::EINVAL));
    JOB.store(HOST, Ordering::Release);
    for op in [1, 2, 3, 4, 5, 6, 9, 10, 11, 12, 13, 921600] {
        assert_eq!(submit(op), Err(Errno::EBUSY));
    }
    JOB.store(OFFLINE, Ordering::Release);
}
