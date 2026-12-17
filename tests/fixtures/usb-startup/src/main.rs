// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
mod program {
    use raven_scheme::Client;
    use usb_hid::startup::{KeyboardStatus, STATUS_PATH};
    raven_rt::entry!(main);

    fn main(args: raven_rt::Args) -> i32 {
        if args.get(1) == Some("publish") {
            // Deliberately no key bytes: the gate must not require a keypress.
            let client = Client::new();
            let handle = client.open(STATUS_PATH, 2).expect("status open");
            let status = KeyboardStatus {
                ready: true,
                vendor: 0x05ac,
                product: 0x021d,
            };
            assert_eq!(client.write(handle, 0, &status.encode()).unwrap(), 5);
            client.close(handle).unwrap();
            let handle = client.open(STATUS_PATH, 1).unwrap();
            let mut bytes = [0; 5];
            assert_eq!(client.read(handle, 0, &mut bytes).unwrap(), 5);
            assert_eq!(KeyboardStatus::decode(&bytes), Some(status));
            client.close(handle).unwrap();
            raven_rt::console_println!("keyboard: test HID ready without keypress");
            return 0;
        }
        // Named getty in the fixture, hence run only AFTER the real init console handoff.
        raven_rt::console_println!("startup-probe: MUST-STAY-LOG-ONLY");
        let _ = raven_rt::debug_write(b"login:\n");
        0
    }
}
#[cfg(not(target_os = "none"))]
fn main() {}
