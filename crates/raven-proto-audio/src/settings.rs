// SPDX-License-Identifier: BSD-3-Clause
//! Shared `/etc/audio.master` codec. Identity zero is the platform output.

/// Master, mute, left and right.
pub type Levels = [u8; 4];
/// Initial levels on a newly discovered output.
pub const INITIAL: Levels = [85, 0, 100, 100];
const LIMIT: usize = 16;
/// Fixed wire size of a checked equaliser profile.
pub const EQ_BYTES: usize = 13;
/// Magic, boot identity and up to sixteen output profiles.
pub const MAX_SETTINGS: usize = 12 + (12 + EQ_BYTES) * LIMIT;

/// Band centres in Hz, low to high.
pub const CENTRES: [u32; 10] = [31, 62, 125, 250, 500, 1000, 2000, 4000, 8000, 16000];
/// Stable preset indexes in the settings record. Custom uses the stored curve.
pub const PRESETS: [&str; 7] = [
    "Flat",
    "Extra bass",
    "Metal",
    "Classic",
    "Pop",
    "Vocal",
    "Custom",
];
/// Index for the user-edited curve.
pub const CUSTOM: u8 = 6;

/// Gains are in dB. A preset never replaces the last custom curve.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Equaliser {
    /// False bypasses the entire stage, including the preamp.
    pub enabled: bool,
    /// Index in PRESETS.
    pub preset: u8,
    /// Input trim, -12 through +12 dB.
    pub preamp: i8,
    /// Last hand-edited band values.
    pub custom: [i8; 10],
}

impl Equaliser {
    /// Bit-transparent default.
    pub const FLAT: Self = Self {
        enabled: true,
        preset: 0,
        preamp: 0,
        custom: [0; 10],
    };
    /// Active curve, without the bypass switch.
    pub fn bands(self) -> [i8; 10] {
        match self.preset {
            1 => [7, 6, 5, 3, 1, 0, 0, 0, 0, 0],
            2 => [4, 5, 3, 0, -3, -2, 2, 4, 4, 3],
            3 => [2, 2, 1, 0, -1, 0, 1, 2, 3, 3],
            4 => [-1, 1, 3, 3, 1, -1, 1, 3, 2, 0],
            5 => [-5, -4, -2, 0, 2, 3, 4, 2, 0, -2],
            CUSTOM => self.custom,
            _ => [0; 10],
        }
    }
    /// Fixed-length payload used by both preview and storage.
    pub fn encode(self) -> [u8; EQ_BYTES] {
        let mut bytes = [0; EQ_BYTES];
        bytes[..3].copy_from_slice(&[self.enabled as u8, self.preset, self.preamp as u8]);
        bytes[3..].copy_from_slice(&self.custom.map(|g| g as u8));
        bytes
    }
    /// Validate every parameter, including inactive custom gains.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let [enabled @ 0..=1, preset @ 0..=CUSTOM, preamp, rest @ ..] = bytes else {
            return None;
        };
        if bytes[2..].iter().any(|&v| !(-12..=12).contains(&(v as i8))) {
            return None;
        }
        Some(Self {
            enabled: *enabled != 0,
            preset: *preset,
            preamp: *preamp as i8,
            custom: <[u8; 10]>::try_from(rest).ok()?.map(|g| g as i8),
        })
    }
}

/// Fixed storage so parsing never allocates in the audio server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    /// Boot preference, independent of the currently monitored device.
    pub default_id: u64,
    entries: [(u64, Levels); LIMIT],
    eq: [Equaliser; LIMIT],
    count: usize,
}

impl Settings {
    /// Initial platform settings.
    pub const INITIAL: Self = Self {
        default_id: 0,
        entries: [(0, INITIAL); LIMIT],
        eq: [Equaliser::FLAT; LIMIT],
        count: 1,
    };
    /// Saved output records, including the platform device.
    pub fn entries(&self) -> &[(u64, Levels)] {
        &self.entries[..self.count]
    }
    /// Look up a profile without inheriting another output's gain.
    pub fn get(&self, id: u64) -> Levels {
        self.entries()
            .iter()
            .find(|e| e.0 == id)
            .map_or(INITIAL, |e| e.1)
    }
    /// Reject bad controls or a full table without replacing another profile.
    pub fn set(&mut self, id: u64, value: Levels) -> Option<()> {
        if !matches!(value, [0..=100, 0..=1, 0..=100, 0..=100]) {
            return None;
        }
        let i = self
            .entries()
            .iter()
            .position(|e| e.0 == id)
            .unwrap_or(self.count);
        *self.entries.get_mut(i)? = (id, value);
        self.count = self.count.max(i + 1);
        Some(())
    }
    /// New outputs always start flat.
    pub fn equaliser(&self, id: u64) -> Equaliser {
        self.entries()
            .iter()
            .position(|p| p.0 == id)
            .map_or(Equaliser::FLAT, |i| self.eq[i])
    }
    /// Assign a validated equaliser to an existing output.
    pub fn set_equaliser(&mut self, id: u64, eq: Equaliser) -> Option<()> {
        let index = self.entries().iter().position(|p| p.0 == id)?;
        self.eq[index] = Equaliser::decode(&eq.encode())?;
        Some(())
    }
    /// Preserve legacy formats when no equaliser data is needed.
    pub fn encode(&self, out: &mut [u8; MAX_SETTINGS]) -> usize {
        let extended = self.eq[..self.count].iter().any(|e| *e != Equaliser::FLAT);
        let stride = if extended { 12 + EQ_BYTES } else { 12 };
        if !extended && self.count == 1 && self.default_id == 0 {
            out[..4].copy_from_slice(&self.get(0));
            return 4;
        }
        out[..4].copy_from_slice(if extended { b"RAV2" } else { b"RAV1" });
        out[4..12].copy_from_slice(&self.default_id.to_le_bytes());
        for (pair, (id, levels)) in out[12..].chunks_exact_mut(stride).zip(self.entries()) {
            pair[..8].copy_from_slice(&id.to_le_bytes());
            pair[8..12].copy_from_slice(levels);
            if extended {
                pair[12..].copy_from_slice(&self.equaliser(*id).encode());
            }
        }
        12 + self.count * stride
    }
    /// Accept legacy master, channel and single USB preference records.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut s = Self::INITIAL;
        match bytes.len() {
            2 => s.set(0, [bytes[0], bytes[1], 100, 100])?,
            4 => s.set(0, bytes.try_into().ok()?)?,
            12 => {
                s.default_id = u64::from_le_bytes(bytes[4..].try_into().ok()?);
                s.set(s.default_id, bytes[..4].try_into().ok()?)?;
            }
            24..=MAX_SETTINGS if bytes.starts_with(b"RAV1") || bytes.starts_with(b"RAV2") => {
                let stride = if bytes[3] == b'2' { 12 + EQ_BYTES } else { 12 };
                if !(bytes.len() - 12).is_multiple_of(stride) {
                    return None;
                }
                s.default_id = u64::from_le_bytes(bytes[4..12].try_into().ok()?);
                s.count = 0;
                for pair in bytes[12..].chunks_exact(stride) {
                    let id = u64::from_le_bytes(pair[..8].try_into().ok()?);
                    if s.entries().iter().any(|e| e.0 == id) {
                        return None;
                    }
                    s.set(id, pair[8..12].try_into().ok()?)?;
                    if stride > 12 {
                        s.set_equaliser(id, Equaliser::decode(&pair[12..])?)?;
                    }
                }
                for id in [0, s.default_id] {
                    if !s.entries().iter().any(|e| e.0 == id) {
                        return None;
                    }
                }
            }
            _ => return None,
        }
        Some(s)
    }
}

#[test]
fn custom_survives_presets_and_reboot() {
    let mut s = Settings::INITIAL;
    s.set(99, INITIAL).unwrap();
    let e = Equaliser {
        enabled: false,
        preset: 2,
        preamp: -4,
        custom: [-12, 12, 0, 1, 2, 3, 4, 5, 6, 7],
    };
    s.set_equaliser(99, e).unwrap();
    let mut b = [0; MAX_SETTINGS];
    let n = s.encode(&mut b);
    let boot = Settings::decode(&b[..n]).unwrap();
    assert_eq!(boot.equaliser(0), Equaliser::FLAT);
    assert_eq!(boot.equaliser(99), e);
    b[n - 1] = 13;
    assert!(Settings::decode(&b[..n]).is_none());
    assert!(Settings::decode(&b[..n - 1]).is_none());
}

#[test]
fn distinct_boot_levels_and_legacy_settings() {
    let mut s = Settings::decode(&[30, 1]).unwrap();
    s.set(23, [55, 0, 97, 65]).unwrap();
    s.default_id = 23;
    let mut bytes = [0; MAX_SETTINGS];
    let n = s.encode(&mut bytes);
    let boot = Settings::decode(&bytes[..n]).unwrap();
    assert_eq!(boot.get(boot.default_id), [55, 0, 97, 65]);
    assert_eq!(boot.get(0), [30, 1, 100, 100]);
    assert_eq!(boot.get(42), INITIAL);
    assert!(Settings::decode(&bytes[..n - 1]).is_none());
    bytes[24] = 0;
    assert!(Settings::decode(&bytes[..n]).is_none());
    assert!(Settings::decode(&[55, 3]).is_none());
}
