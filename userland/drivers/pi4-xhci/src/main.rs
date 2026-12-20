// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Pi 4 xHCI userspace driver.
//!
//! The `test` argument runs the host-backed fake keyboard path used by the `pi4-usb` qtest: the
//! D1 `raven-pi4-xhci` ring seam plus S61 enumeration and S62 boot-keyboard service. The default
//! mode maps BAR0, the configuration page, DMA and the legacy IRQ and drives the standard xHCI
//! controller through `raven-xhci`; nested-hub keyboard input and HDMI login are board-verified.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(any(target_os = "none", test))]
extern crate alloc;

#[cfg(target_os = "none")]
mod boot_wait;
#[cfg(target_os = "none")]
mod fake;
#[cfg(target_os = "none")]
mod kbd;
#[cfg(any(target_os = "none", test))]
mod keyboard;
#[cfg(target_os = "none")]
mod real;

#[cfg(target_os = "none")]
mod program {
    use alloc::format;
    use raven_rt::entry;

    fn log_error(message: &str) {
        let text = format!("pi4-xhci: {message}\n");
        let _ = raven_rt::sys::log_write(text.as_bytes());
    }

    entry!(main);

    fn main(args: raven_rt::Args) -> i32 {
        if args.get(1) == Some("boot-wait") {
            super::boot_wait::run();
            return 0;
        }
        if args.get(1) == Some("test") {
            return match super::fake::run() {
                Ok(()) => 0,
                Err(message) => {
                    log_error(&message);
                    1
                }
            };
        }
        match super::real::run(args) {
            Ok(()) => 0,
            Err(message) => {
                log_error(&message);
                1
            }
        }
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
