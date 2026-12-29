// SPDX-License-Identifier: BSD-3-Clause
//! Shared `/etc/audio.master` codec. Identity zero is the platform output.

/// Master, mute, left and right.
pub type Levels = [u8; 4];
/// Initial levels on a newly discovered output.
pub const INITIAL: Levels = [85, 0, 100, 100];
const LIMIT: usize = 16;
/// Magic, boot identity and up to sixteen identity/level pairs.
pub const MAX_SETTINGS: usize = 12 + 12 * LIMIT;

/// Fixed storage so parsing never allocates in the audio server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    /// Boot preference, independent of the currently monitored device.
    pub default_id: u64,
    entries: [(u64, Levels); LIMIT],
    count: usize,
}

impl Settings {
    /// Initial platform settings.
    pub const INITIAL: Self = Self {
        default_id: 0,
        entries: [(0, INITIAL); LIMIT],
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
    /// Keep the original four-byte format on single-output machines.
    pub fn encode(&self, out: &mut [u8; MAX_SETTINGS]) -> usize {
        if self.count == 1 && self.default_id == 0 {
            out[..4].copy_from_slice(&self.get(0));
            return 4;
        }
        out[..4].copy_from_slice(b"RAV1");
        out[4..12].copy_from_slice(&self.default_id.to_le_bytes());
        for (pair, (id, levels)) in out[12..].chunks_exact_mut(12).zip(self.entries()) {
            pair[..8].copy_from_slice(&id.to_le_bytes());
            pair[8..].copy_from_slice(levels);
        }
        12 + self.count * 12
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
            24..=MAX_SETTINGS if bytes.starts_with(b"RAV1") && bytes.len().is_multiple_of(12) => {
                s.default_id = u64::from_le_bytes(bytes[4..12].try_into().ok()?);
                s.count = 0;
                for pair in bytes[12..].chunks_exact(12) {
                    let id = u64::from_le_bytes(pair[..8].try_into().ok()?);
                    if s.entries().iter().any(|e| e.0 == id) {
                        return None;
                    }
                    s.set(id, pair[8..].try_into().ok()?)?;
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
