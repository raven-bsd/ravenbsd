// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Keyboard readiness is a configured, primed input pipe, never the first keypress.

/// Separate from the byte queue so readiness polling cannot consume user input.
pub const STATUS_PATH: &str = "kbd:status";
/// Fixed native status wire length.
pub const STATUS_LEN: usize = 5;

/// Snapshot published by the hardware driver after HID initialization.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeyboardStatus {
    /// Input transfers have been queued successfully.
    pub ready: bool,
    /// USB vendor.
    pub vendor: u16,
    /// USB product.
    pub product: u16,
}

impl KeyboardStatus {
    /// Encode a complete atomic status update.
    pub fn encode(self) -> [u8; STATUS_LEN] {
        let vendor = self.vendor.to_le_bytes();
        let product = self.product.to_le_bytes();
        [
            u8::from(self.ready),
            vendor[0],
            vendor[1],
            product[0],
            product[1],
        ]
    }

    /// Reject partial or malformed updates without changing the prior status.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != STATUS_LEN || bytes[0] > 1 {
            return None;
        }
        Some(Self {
            ready: bytes[0] != 0,
            vendor: u16::from_le_bytes([bytes[1], bytes[2]]),
            product: u16::from_le_bytes([bytes[3], bytes[4]]),
        })
    }
}

/// Bounded boot check; the hardware service remains alive after timeout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootCheck {
    /// Keep polling.
    Pending,
    /// HID initialized without needing user input.
    Ready(KeyboardStatus),
    /// Release login even if hardware is absent or failed.
    TimedOut,
}

/// Pure timing decision used by the boot helper.
pub fn boot_check(elapsed_ms: u64, budget_ms: u64, status: Option<KeyboardStatus>) -> BootCheck {
    if let Some(status) = status.filter(|status| status.ready) {
        BootCheck::Ready(status)
    } else if elapsed_ms >= budget_ms {
        BootCheck::TimedOut
    } else {
        BootCheck::Pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ready_does_not_depend_on_any_keyboard_bytes() {
        let status = KeyboardStatus {
            ready: true,
            vendor: 0x05ac,
            product: 0x021d,
        };
        assert_eq!(KeyboardStatus::decode(&status.encode()), Some(status));
        assert_eq!(
            boot_check(1234, 5000, Some(status)),
            BootCheck::Ready(status)
        );
    }
    #[test]
    fn absent_and_failed_devices_release_login_at_the_bound() {
        for status in [None, Some(KeyboardStatus::default())] {
            assert_eq!(boot_check(4999, 5000, status), BootCheck::Pending);
            assert_eq!(boot_check(5000, 5000, status), BootCheck::TimedOut);
        }
    }
    #[test]
    fn partial_updates_are_not_readiness_and_detach_clears_the_state() {
        assert!(KeyboardStatus::decode(&[1, 0, 0]).is_none());
        assert!(KeyboardStatus::decode(&[2, 0, 0, 0, 0]).is_none());
        assert!(
            !KeyboardStatus::decode(&KeyboardStatus::default().encode())
                .unwrap()
                .ready
        );
    }
}
