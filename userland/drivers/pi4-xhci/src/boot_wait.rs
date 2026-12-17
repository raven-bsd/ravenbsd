// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! One-shot pre-login assessment. Timeout never kills the long-lived hotplug driver.

use raven_scheme::Client;
use usb_hid::startup::{BootCheck, KeyboardStatus, STATUS_LEN, STATUS_PATH, boot_check};

pub fn run() {
    let client = Client::new();
    let start = monotonic_ms();
    // Fixed poll count is a second bound if the monotonic clock is unavailable.
    for tick in 0..=100 {
        let status = client.open(STATUS_PATH, 1).ok().and_then(|handle| {
            let mut bytes = [0; STATUS_LEN];
            let count = client.read(handle, 0, &mut bytes).ok();
            let _ = client.close(handle);
            count.and_then(|count| KeyboardStatus::decode(&bytes[..count]))
        });
        let elapsed = start
            .zip(monotonic_ms())
            .map_or(tick * 50, |(start, now)| now.saturating_sub(start));
        match boot_check(elapsed.max(tick * 50), 5000, status) {
            BootCheck::Ready(_) => return, // Driver logged identity before publishing readiness.
            BootCheck::TimedOut => {
                raven_rt::console_println!("keyboard: unavailable; hotplug remains active");
                return;
            }
            BootCheck::Pending => {
                let _ = raven_rt::nanosleep(50_000_000);
            }
        }
    }
}

fn monotonic_ms() -> Option<u64> {
    let time = raven_rt::clock_get(raven_abi::types::clock::MONOTONIC).ok()?;
    Some(
        u64::try_from(time.tv_sec)
            .ok()?
            .saturating_mul(1000)
            .saturating_add(u64::try_from(time.tv_nsec).ok()? / 1_000_000),
    )
}
