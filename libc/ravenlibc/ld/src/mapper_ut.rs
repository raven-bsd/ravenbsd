// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use crate::mapper::{FileId, LoaderFile, MapErrKind, Prot};
use raven_libc_elf::{MapStep, SegmentPlan, StepKind};

#[derive(Default)]
struct Fake {
    base: u64,
    calls: Vec<u64>,
    sources: Vec<MapSource>,
    fail_first: usize,
    releases: Vec<(u64, u64)>,
    fail_after_first: Option<MapErrKind>,
}

impl Mapper for Fake {
    fn open(&mut self, _path: &[u8]) -> Result<LoaderFile, MapErrKind> {
        Err(MapErrKind::NoEnt)
    }
    fn read(
        &mut self,
        _file: &LoaderFile,
        _offset: u64,
        _buf: &mut [u8],
    ) -> Result<usize, MapErrKind> {
        Err(MapErrKind::Io)
    }
    fn close(&mut self, _file: LoaderFile) {}
    fn reserve(&mut self, _len: u64) -> Result<u64, MapErrKind> {
        Ok(self.base)
    }
    fn release(&mut self, base: u64, len: u64) -> Result<(), MapErrKind> {
        self.releases.push((base, len));
        Ok(())
    }
    fn map_fixed(
        &mut self,
        addr: u64,
        _len: u64,
        prot: Prot,
        src: MapSource,
    ) -> Result<(), MapErrKind> {
        if self.fail_first > 0 {
            self.fail_first = self.fail_first.saturating_sub(1);
            return Err(MapErrKind::Exists);
        }
        assert!(!prot.is_wx());
        if !self.calls.is_empty()
            && let Some(error) = self.fail_after_first
        {
            return Err(error);
        }
        self.calls.push(addr);
        self.sources.push(src);
        Ok(())
    }
    fn protect(&mut self, _addr: u64, _len: u64, _prot: Prot) -> Result<(), MapErrKind> {
        Ok(())
    }
}

fn project() -> SegmentPlan {
    SegmentPlan {
        reserve_len: 0x2000,
        base_vaddr: 0x1000,
        steps: vec![
            MapStep {
                vaddr: 0x1000,
                len: 0x1000,
                file_off: 0,
                prot: 5,
                kind: StepKind::File,
            },
            MapStep {
                vaddr: 0x2000,
                len: 0x1000,
                file_off: 0,
                prot: 6,
                kind: StepKind::Zero,
            },
        ],
        relro: None,
        tls: None,
        eh_frame: None,
    }
}

#[test]
#[cfg(target_os = "linux")]
fn host_overlay_requires_an_unused_part_of_its_own_reservation() {
    let (mut owner, _, _) = crate::host_mapper::HostMapper::new();
    let (mut other, _, _) = crate::host_mapper::HostMapper::new();
    let base = owner.reserve(8192).unwrap();
    let first = owner.map_fixed(base, 4096, Prot::RW, MapSource::Anonymous);
    let duplicate = owner.map_fixed(base, 4096, Prot::READ, MapSource::Anonymous);
    let foreign = other.map_fixed(base + 4096, 4096, Prot::READ, MapSource::Anonymous);
    owner.release(base, 8192).unwrap();
    assert_eq!(first, Ok(()));
    assert_eq!(duplicate, Err(MapErrKind::Exists));
    assert_eq!(foreign, Err(MapErrKind::Inval));
    assert!(owner.ranges().is_empty());
}

#[test]
fn the_mapping_sequence_maps_each_step() {
    let mut fake = Fake {
        base: 0x7f00_0000,
        calls: Vec::new(),
        sources: Vec::new(),
        fail_first: 0,
        ..Fake::default()
    };
    let file = LoaderFile {
        handle: 1,
        id: FileId::default(),
    };
    let mapped = map_object(&project(), &file, &mut fake).expect("map");
    assert_eq!(mapped.bias, 0x7f00_0000 - 0x1000);
    assert_eq!(fake.calls.len(), 2);
    assert_eq!(fake.calls[0], 0x7f00_0000);
    assert!(fake.releases.is_empty());
    assert_eq!(fake.sources[0], MapSource::File { file: 1, offset: 0 });
}

#[test]
fn failed_overlay_releases_the_entire_reservation_once() {
    for error in [
        MapErrKind::Access,
        MapErrKind::Io,
        MapErrKind::NoMem,
        MapErrKind::NoSys,
        MapErrKind::Inval,
    ] {
        let mut fake = Fake {
            base: 0x7000,
            fail_after_first: Some(error),
            ..Fake::default()
        };
        let file = LoaderFile {
            handle: 1,
            id: FileId::default(),
        };
        assert_eq!(map_object(&project(), &file, &mut fake), Err(error));
        assert_eq!(fake.releases, [(0x7000, 0x2000)]);
        assert_eq!(fake.calls, [0x7000]);
    }
}

#[test]
fn a_step_outside_the_reservation_never_replaces_a_neighbor() {
    let mut fake = Fake {
        base: 0x7000,
        ..Fake::default()
    };
    let file = LoaderFile {
        handle: 1,
        id: FileId::default(),
    };
    let mut plan = project();
    plan.steps[1].vaddr = 0x3000;
    assert_eq!(map_object(&plan, &file, &mut fake), Err(MapErrKind::Inval));
    assert!(!fake.calls.contains(&0x9000));
    assert_eq!(fake.releases, [(0x7000, 0x2000)]);
}

#[test]
fn a_fixed_collision_is_retried() {
    let mut fake = Fake {
        base: 0x7f00_0000,
        calls: Vec::new(),
        sources: Vec::new(),
        fail_first: 3,
        ..Fake::default()
    };
    let file = LoaderFile {
        handle: 1,
        id: FileId::default(),
    };
    assert!(map_object(&project(), &file, &mut fake).is_ok());
}

#[test]
fn more_than_eight_collisions_fail() {
    let mut fake = Fake {
        base: 0x7f00_0000,
        calls: Vec::new(),
        sources: Vec::new(),
        fail_first: 100,
        ..Fake::default()
    };
    let file = LoaderFile {
        handle: 1,
        id: FileId::default(),
    };
    assert_eq!(
        map_object(&project(), &file, &mut fake),
        Err(MapErrKind::Exists)
    );
}

#[test]
fn a_write_execute_protection_is_refused() {
    let mut plan = project();
    if let Some(step) = plan.steps.first_mut() {
        step.prot = 7;
    }
    let mut fake = Fake {
        base: 0x7f00_0000,
        calls: Vec::new(),
        sources: Vec::new(),
        fail_first: 0,
        ..Fake::default()
    };
    let file = LoaderFile {
        handle: 1,
        id: FileId::default(),
    };
    assert_eq!(map_object(&plan, &file, &mut fake), Err(MapErrKind::Inval));
}

#[test]
fn the_target_file_layer_is_a_clear_enosys() {
    assert_eq!(file_layer_unavailable(), MapErrKind::NoSys);
    assert_eq!(file_layer_unavailable().errno(), 38);
}

#[test]
fn the_protection_union_is_exact() {
    assert_eq!(Prot::READ.union(Prot::WRITE), Prot::RW);
    assert!(!Prot::RW.is_wx());
    assert!(Prot::RW.union(Prot::EXEC).is_wx());
}

#[test]
fn the_page_tail_is_zero_and_not_remapped() {
    let plan = SegmentPlan {
        reserve_len: 0x4000,
        base_vaddr: 0x1000,
        steps: vec![
            MapStep {
                vaddr: 0x1000,
                len: 0x2000,
                file_off: 0,
                prot: 5,
                kind: StepKind::File,
            },
            MapStep {
                vaddr: 0x2800,
                len: 0x800,
                file_off: 0,
                prot: 5,
                kind: StepKind::Tail,
            },
            MapStep {
                vaddr: 0x3000,
                len: 0x1000,
                file_off: 0,
                prot: 6,
                kind: StepKind::Zero,
            },
        ],
        relro: None,
        tls: None,
        eh_frame: None,
    };
    let mut fake = Fake {
        base: 0x7f00_0000,
        calls: Vec::new(),
        sources: Vec::new(),
        fail_first: 0,
        ..Fake::default()
    };
    let file = LoaderFile {
        handle: 1,
        id: FileId::default(),
    };
    let _ = map_object(&plan, &file, &mut fake).expect("map");
    assert_eq!(fake.calls.len(), 2, "the Tail step must not be mapped");
    match fake.sources.first() {
        Some(MapSource::CopyOfFile { len, .. }) => assert_eq!(*len, 0x1800),
        other => panic!("unexpected source: {other:?}"),
    }
}

#[test]
fn a_file_read_is_split_at_the_capture_cap() {
    // The libcrypto RX segment (0x447000 bytes) failed with E2BIG on the guest loader when it
    // was requested in one `PREAD`.
    assert_eq!(request_len(0x447000), MAX_TRANSFER);
}

#[test]
fn a_file_read_at_the_capture_cap_is_requested_whole() {
    assert_eq!(request_len(MAX_TRANSFER), MAX_TRANSFER);
    assert_eq!(request_len(0x214000), 0x214000);
    assert_eq!(request_len(0), 0);
}
