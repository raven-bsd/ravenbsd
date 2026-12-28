// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use raven_abi::errno::Errno;
use raven_plat::GpioArbiter;

#[test]
fn pwm_lease_is_exclusive_and_rolls_back_partial_claims() {
    let mut pins = GpioArbiter::new();
    pins.claim(41, 7).unwrap();
    assert_eq!(claim_audio(&mut pins, 8), Err(Errno::EBUSY));
    assert!(!pins.is_claimed(40));
    pins.release(41, 7).unwrap();
    claim_audio(&mut pins, 8).unwrap();
    assert_eq!(claim_audio(&mut pins, 9), Err(Errno::EBUSY));
    assert_eq!(pins.claim(41, 9), Err(Errno::EBUSY));
}
