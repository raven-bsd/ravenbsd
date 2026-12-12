// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! V1 metadata record shared by the DTrace producer and consumer.

/// Wire length of one V1 record, in bytes.
pub const RECORD_BYTES: usize = 88;

/// Supported ring CPU count.
pub const CAPTURE_CPUS: usize = 8;
/// Wire length of one V1 `INFO` status snapshot.
pub const INFO_BYTES: usize = 280;

/// One CPU's capture counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(missing_docs)] // Named wire counters; their invariants are checked at seal.
pub struct CaptureCpuStats {
    pub pushed: u64,
    pub popped: u64,
    pub dropped_full: u64,
}

/// V1 `INFO` snapshot. Armed snapshots may contain counters sampled at different instants.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(missing_docs)]
pub struct CaptureInfo {
    pub state: u32,
    pub generation: u64,
    pub start_ns: u64,
    pub deadline_ns: u64,
    pub cut_ns: u64,
    pub sample_ns: u64,
    pub attempts: u64,
    pub unsupported_cpu: u64,
    pub copy_lost: u64,
    pub coverage_miss: u64,
    pub pending: u64,
    pub cpus: [CaptureCpuStats; CAPTURE_CPUS],
}

impl CaptureInfo {
    /// Encode the fixed-size little-endian status.
    #[must_use]
    pub fn encode(self) -> [u8; INFO_BYTES] {
        let mut bytes = [0; INFO_BYTES];
        bytes[..4].copy_from_slice(&1u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&self.state.to_le_bytes());
        let words = [
            self.generation,
            self.start_ns,
            self.deadline_ns,
            self.cut_ns,
            self.sample_ns,
            self.attempts,
            self.unsupported_cpu,
            self.copy_lost,
            self.coverage_miss,
            self.pending,
        ];
        let counters = self
            .cpus
            .into_iter()
            .flat_map(|cpu| [cpu.pushed, cpu.popped, cpu.dropped_full]);
        for (out, value) in bytes[8..]
            .chunks_exact_mut(8)
            .zip(words.into_iter().chain(counters))
        {
            out.copy_from_slice(&value.to_le_bytes());
        }
        bytes
    }

    /// Decode the versioned status; check reconciliation when it is sealed.
    #[must_use]
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; INFO_BYTES] = bytes.try_into().ok()?;
        if u32::from_le_bytes(at(bytes, 0)?) != 1 {
            return None;
        }
        let word = |offset| at(bytes, offset).map(u64::from_le_bytes);
        let mut cpus = [CaptureCpuStats::default(); CAPTURE_CPUS];
        for (index, row) in cpus.iter_mut().enumerate() {
            let offset = 88usize.checked_add(index.checked_mul(24)?)?;
            *row = CaptureCpuStats {
                pushed: word(offset)?,
                popped: word(offset.checked_add(8)?)?,
                dropped_full: word(offset.checked_add(16)?)?,
            };
        }
        let info = Self {
            state: u32::from_le_bytes(at(bytes, 4)?),
            generation: word(8)?,
            start_ns: word(16)?,
            deadline_ns: word(24)?,
            cut_ns: word(32)?,
            sample_ns: word(40)?,
            attempts: word(48)?,
            unsupported_cpu: word(56)?,
            copy_lost: word(64)?,
            coverage_miss: word(72)?,
            pending: word(80)?,
            cpus,
        };
        if info.generation == 0
            || info.generation > i64::MAX as u64
            || info.start_ns >= info.deadline_ns
            || info.sample_ns < info.start_ns
        {
            return None;
        }
        match info.state {
            1 if info.cut_ns == 0 => Some(info),
            2 if (info.start_ns..=info.deadline_ns.min(info.sample_ns)).contains(&info.cut_ns) => {
                info.sealed_accounting().map(|()| info)
            }
            _ => None,
        }
    }

    fn sealed_accounting(self) -> Option<()> {
        let mut attempts = self.unsupported_cpu;
        let mut pending = 0u64;
        let mut popped = 0u64;
        for cpu in self.cpus {
            attempts = attempts
                .checked_add(cpu.pushed)?
                .checked_add(cpu.dropped_full)?;
            pending = pending.checked_add(cpu.pushed.checked_sub(cpu.popped)?)?;
            popped = popped.checked_add(cpu.popped)?;
        }
        (attempts == self.attempts && pending == self.pending && self.copy_lost <= popped)
            .then_some(())
    }
}

/// Read a fixed-width field without relying on Rust struct layout.
fn at<const N: usize>(bytes: &[u8], offset: usize) -> Option<[u8; N]> {
    bytes.get(offset..)?.first_chunk().copied()
}

/// One V1 event. The Rust layout is not the wire format.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(missing_docs)] // Fields and offsets are specified together at the codec.
pub struct CaptureRecord {
    pub seq: u64,
    pub ns: u64,
    pub root: u64,
    pub id: u64,
    pub parent: u64,
    pub detail: u64,
    pub pid: u64,
    pub peer_pid: u64,
    pub tid: u32,
    pub peer_tid: u32,
    pub op: u32,
    pub status: i32,
    pub cpu: u16,
    pub kind: u16,
    pub parent_kind: u8,
    pub role: u8,
    pub peer_role: u8,
    pub aux: u8,
}

impl CaptureRecord {
    /// All-zero metadata used only as a producer construction base.
    pub const EMPTY: Self = Self {
        seq: 0,
        ns: 0,
        root: 0,
        id: 0,
        parent: 0,
        detail: 0,
        pid: 0,
        peer_pid: 0,
        tid: 0,
        peer_tid: 0,
        op: 0,
        status: 0,
        cpu: 0,
        kind: 0,
        parent_kind: 0,
        role: 0,
        peer_role: 0,
        aux: 0,
    };

    /// Pack a V1 event into a slot of the existing legacy-sized ring.
    #[must_use]
    pub fn pack_slot(self) -> super::ring::Record {
        // Use the six existing 64-bit words and the CPU/kind fields directly.
        // The extra words live in the internal path storage, not a second ring.
        let mut slot = super::ring::Record {
            sequence: self.seq,
            timestamp_ns: self.ns,
            arg0: self.root,
            arg1: self.id,
            arg2: self.parent,
            arg3: self.detail,
            cpu: self.cpu,
            probe: self.kind,
            ..super::ring::Record::EMPTY
        };
        let bytes = self.encode();
        slot.path[..32].copy_from_slice(&bytes[48..80]);
        slot.path[32..36].copy_from_slice(&bytes[84..88]);
        slot
    }

    /// Decode a V1 slot. The caller must enforce the bank's capture mode.
    #[must_use]
    pub fn unpack_slot(slot: super::ring::Record) -> Option<Self> {
        let mut bytes = [0; RECORD_BYTES];
        let words = [
            slot.sequence,
            slot.timestamp_ns,
            slot.arg0,
            slot.arg1,
            slot.arg2,
            slot.arg3,
        ];
        for (out, value) in bytes[..48].chunks_exact_mut(8).zip(words) {
            out.copy_from_slice(&value.to_le_bytes());
        }
        bytes[48..80].copy_from_slice(&slot.path[..32]);
        bytes[80..82].copy_from_slice(&slot.cpu.to_le_bytes());
        bytes[82..84].copy_from_slice(&slot.probe.to_le_bytes());
        bytes[84..88].copy_from_slice(&slot.path[32..36]);
        Self::decode(&bytes)
    }

    /// Encode according to the V1 layout.
    #[must_use]
    pub fn encode(self) -> [u8; RECORD_BYTES] {
        let mut bytes = [0; RECORD_BYTES];
        bytes[0..8].copy_from_slice(&self.seq.to_le_bytes());
        bytes[8..16].copy_from_slice(&self.ns.to_le_bytes());
        bytes[16..24].copy_from_slice(&self.root.to_le_bytes());
        bytes[24..32].copy_from_slice(&self.id.to_le_bytes());
        bytes[32..40].copy_from_slice(&self.parent.to_le_bytes());
        bytes[40..48].copy_from_slice(&self.detail.to_le_bytes());
        bytes[48..56].copy_from_slice(&self.pid.to_le_bytes());
        bytes[56..64].copy_from_slice(&self.peer_pid.to_le_bytes());
        bytes[64..68].copy_from_slice(&self.tid.to_le_bytes());
        bytes[68..72].copy_from_slice(&self.peer_tid.to_le_bytes());
        bytes[72..76].copy_from_slice(&self.op.to_le_bytes());
        bytes[76..80].copy_from_slice(&self.status.to_le_bytes());
        bytes[80..82].copy_from_slice(&self.cpu.to_le_bytes());
        bytes[82..84].copy_from_slice(&self.kind.to_le_bytes());
        bytes[84..88].copy_from_slice(&[self.parent_kind, self.role, self.peer_role, self.aux]);
        bytes
    }

    /// Decode an exact-size V1 record, rejecting unsupported fields.
    #[must_use]
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; RECORD_BYTES] = bytes.try_into().ok()?;
        let event = Self {
            seq: u64::from_le_bytes(at(bytes, 0)?),
            ns: u64::from_le_bytes(at(bytes, 8)?),
            root: u64::from_le_bytes(at(bytes, 16)?),
            id: u64::from_le_bytes(at(bytes, 24)?),
            parent: u64::from_le_bytes(at(bytes, 32)?),
            detail: u64::from_le_bytes(at(bytes, 40)?),
            pid: u64::from_le_bytes(at(bytes, 48)?),
            peer_pid: u64::from_le_bytes(at(bytes, 56)?),
            tid: u32::from_le_bytes(at(bytes, 64)?),
            peer_tid: u32::from_le_bytes(at(bytes, 68)?),
            op: u32::from_le_bytes(at(bytes, 72)?),
            status: i32::from_le_bytes(at(bytes, 76)?),
            cpu: u16::from_le_bytes(at(bytes, 80)?),
            kind: u16::from_le_bytes(at(bytes, 82)?),
            parent_kind: bytes[84],
            role: bytes[85],
            peer_role: bytes[86],
            aux: bytes[87],
        };
        event.valid().then_some(event)
    }

    pub(super) fn valid(self) -> bool {
        if self.seq == 0
            || usize::from(self.cpu) >= CAPTURE_CPUS
            || self.role > 5
            || self.peer_role > 5
            || self.parent_kind > 3
            || (self.parent == 0) != (self.parent_kind == 0)
        {
            return false;
        }
        let rootless = matches!(self.kind, 15..=17);
        if (self.root == 0) != rootless || (self.id == 0) != rootless {
            return false;
        }
        if rootless && (self.parent != 0 || self.tid != 0 || self.op != 0) {
            return false;
        }
        let has_peer = matches!(self.kind, 3..=8 | 18..=19);
        if (self.peer_pid != 0) != has_peer
            || (!has_peer && (self.peer_tid != 0 || self.peer_role != 0))
            || (self.pid == 0) != (self.kind == 16)
        {
            return false;
        }
        if self.detail != 0 && !matches!(self.kind, 9..=14) {
            return false;
        }
        let errno = (0..=4095).contains(&self.status);
        match self.kind {
            1 | 3..=5 => self.aux == 0 && self.status == 0,
            2 => self.aux == 0 && errno,
            6 => matches!(self.aux, 1 | 2),
            7 => self.aux == 3,
            8 => self.aux == 0 && self.status > 0 && errno,
            9..=11 => {
                self.aux == 0
                    && self.detail != 0
                    && match self.op {
                        1 => self.parent_kind == 2,
                        2 | 3 => self.parent_kind == 3,
                        4 => self.parent_kind != 0,
                        _ => false,
                    }
                    && if self.kind == 9 {
                        self.status == 0
                    } else {
                        errno
                    }
            }
            12..=14 => {
                matches!(self.op, 1 | 2)
                    && match self.kind {
                        12 => self.aux == 0 && self.status == 0,
                        13 => (1..=4).contains(&self.aux) && self.status == 0,
                        _ if self.aux == 5 => errno,
                        _ if self.op == 1 => self.aux == 1 && self.status == 0,
                        _ => (2..=4).contains(&self.aux) && self.status == 0,
                    }
            }
            15 => self.aux == 0,
            16 => self.aux == 0 && self.role == 0 && self.status == 0,
            17 => self.aux == 0 && self.role != 0 && self.status == 0,
            18 | 19 => {
                self.aux == 0
                    && self.peer_role == 3
                    && matches!(self.op, 1..=3)
                    && if self.kind == 18 {
                        self.status == 0
                    } else {
                        errno
                    }
            }
            _ => false,
        }
    }
}

#[cfg(test)]
#[path = "capture_ut.rs"]
mod tests;
