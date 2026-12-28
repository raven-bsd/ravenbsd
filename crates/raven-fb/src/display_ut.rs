// SPDX-License-Identifier: BSD-3-Clause
use crate::display::{Capabilities, Changes, DisplayDriver, Monitor, Timing};

// DEL-TLD1280's preferred DTD. No identity bytes are required for selection.
const PANEL: [u8; 18] = [
    0x24, 0x13, 0, 0x20, 0x41, 88, 24, 0x20, 40, 104, 0x36, 0, 0, 0, 0, 0, 0, 0x1a,
];

fn checksum(block: &mut [u8; 128]) {
    block[127] = block[..127].iter().fold(0u8, |s, b| s.wrapping_sub(*b));
}

fn base() -> [u8; 128] {
    let mut b = [0; 128];
    b[..8].copy_from_slice(&[0, 255, 255, 255, 255, 255, 255, 0]);
    b[18..20].copy_from_slice(&[1, 4]);
    b[24] = 2;
    b[54..72].copy_from_slice(&PANEL);
    checksum(&mut b);
    b
}

#[derive(Default)]
struct Driver {
    limit: u32,
    writes: usize,
}

impl DisplayDriver for Driver {
    type Output = Timing;
    fn supports(&self, timing: &Timing) -> bool {
        timing.clock_hz <= self.limit
    }
    fn program(&mut self, timing: Timing) -> Self::Output {
        self.writes += 1;
        timing
    }
}

#[test]
fn physical_size_prefers_dtd_millimetres_and_rejects_conflicting_reports() {
    let mut b = base();
    assert_eq!(Monitor::parse(&b).unwrap().physical_mm(), None);
    b[21..23].copy_from_slice(&[22, 13]);
    checksum(&mut b);
    assert_eq!(Monitor::parse(&b).unwrap().physical_mm(), Some((220, 130)));
    b[66..69].copy_from_slice(&[221, 129, 0]);
    checksum(&mut b);
    assert_eq!(Monitor::parse(&b).unwrap().physical_mm(), Some((221, 129)));
    b[21] = 45;
    checksum(&mut b);
    assert_eq!(Monitor::parse(&b).unwrap().physical_mm(), None);
    b[21..23].copy_from_slice(&[0, 0]);
    b[66..69].copy_from_slice(&[0x13, 0x2a, 0x21]);
    checksum(&mut b);
    assert_eq!(Monitor::parse(&b).unwrap().physical_mm(), Some((531, 298)));
}

#[test]
fn del_tld1280_is_derived_from_descriptor_alone() {
    let mut d = Driver {
        limit: 49_000_000,
        writes: 0,
    };
    let m = Monitor::parse(&base()).unwrap();
    let mode = m.configure(&mut d).unwrap();
    assert_eq!(mode.horizontal, [1024, 1, 40, 104, 144]);
    assert_eq!(mode.vertical, [600, 0, 3, 6, 15]);
    assert_eq!(mode.clock_hz, 49_000_000);
    assert_eq!(mode.refresh_millihz(), 59_852);
    assert_eq!(d.writes, 1);
}

#[test]
fn timing_edges_and_hardware_limits_are_shared() {
    let m = Monitor::parse(&base()).unwrap();
    let mode = m.progressive.unwrap();
    assert_eq!(mode.horizontal_edges(), (1064, 1168, 1312));
    assert_eq!(mode.vertical_edges(), (603, 609, 624));
    let caps = Capabilities {
        clock_hz: 25_000_000..=49_000_000,
        max_width: 1024,
        max_height: 600,
        horizontal_step: 2,
    };
    assert!(caps.supports(&mode));
    let mut b = base();
    b[62] += 1;
    checksum(&mut b);
    let odd = Monitor::parse(&b).unwrap().progressive.unwrap();
    assert!(!caps.supports(&odd));
    let mut other = Capabilities {
        horizontal_step: 1,
        ..caps
    };
    assert!(other.supports(&odd));
    other.max_height -= 1;
    assert!(!other.supports(&odd));
}

#[test]
fn preferred_then_compatible_fallback_including_cta() {
    let mut b = base();
    b[72..90].copy_from_slice(&PANEL);
    b[72..74].copy_from_slice(&4500u16.to_le_bytes());
    b[126] = 1;
    checksum(&mut b);
    let mut m = Monitor::parse(&b).unwrap();
    let mut d = Driver {
        limit: 50_000_000,
        writes: 0,
    };
    assert_eq!(m.configure(&mut d).unwrap().clock_hz, 49_000_000);
    d.limit = 46_000_000;
    assert_eq!(m.configure(&mut d).unwrap().clock_hz, 45_000_000);
    let mut ext = [0; 128];
    ext[..4].copy_from_slice(&[2, 3, 4, 1]);
    ext[4..22].copy_from_slice(&PANEL);
    ext[4..6].copy_from_slice(&4400u16.to_le_bytes());
    assert!(!m.add_cta(&ext));
    checksum(&mut ext);
    assert!(m.add_cta(&ext));
    assert_eq!(m.configure(&mut d).unwrap().clock_hz, 44_000_000);
    d.limit = 0;
    assert!(m.configure(&mut d).is_none());
    assert_eq!(d.writes, 3);
}

#[test]
fn malformed_blocks_and_invalid_timings_never_program() {
    let mut b = base();
    assert!(Monitor::parse(&b[..127]).is_none());
    b[24] ^= 2;
    assert!(Monitor::parse(&b).is_none());
    let mut d = Driver {
        limit: u32::MAX,
        writes: 0,
    };
    for (index, value) in [(0, 1), (18, 0), (71, 0x9a), (63, 0), (62, 250), (64, 0xff)] {
        let mut b = base();
        b[index] = value;
        checksum(&mut b);
        assert!(
            Monitor::parse(&b)
                .and_then(|m| m.configure(&mut d))
                .is_none()
        );
    }
    assert_eq!(d.writes, 0);
}

#[test]
fn changes_debounce_disconnect_reconnect_and_same_size_new_clock() {
    let a = Monitor::parse(&base());
    let mut b = base();
    b[54] += 1;
    checksum(&mut b);
    let b = Monitor::parse(&b);
    let mut changes = Changes::new(None);
    for (sample, changed) in [
        (None, false),
        (a, false),
        (a, true),
        (a, false),
        (None, false),
        (a, false),
        (b, false),
        (b, true),
        (None, false),
        (None, true),
        (b, false),
        (b, true),
    ] {
        assert_eq!(changes.observe(sample), changed);
    }
}
