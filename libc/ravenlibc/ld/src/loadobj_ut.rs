// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use crate::mapper::{FileId, LoaderFile, MapErrKind, MapSource, Mapper, Platform, Prot};
use raven_libc_elf::{ApplyError, IfuncArg, RelocApplier, TlsDesc};

/// A platform that has exactly `/present/libx.so` and nothing else.
struct CandidatePlatform;

impl Mapper for CandidatePlatform {
    fn open(&mut self, path: &[u8]) -> Result<LoaderFile, MapErrKind> {
        if path == b"/present/libx.so" {
            Ok(LoaderFile {
                handle: 1,
                id: FileId::default(),
            })
        } else {
            Err(MapErrKind::NoEnt)
        }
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
        Err(MapErrKind::NoMem)
    }

    fn release(&mut self, _base: u64, _len: u64) -> Result<(), MapErrKind> {
        Ok(())
    }

    fn map_fixed(
        &mut self,
        _addr: u64,
        _len: u64,
        _prot: Prot,
        _src: MapSource,
    ) -> Result<(), MapErrKind> {
        Err(MapErrKind::NoMem)
    }

    fn protect(&mut self, _addr: u64, _len: u64, _prot: Prot) -> Result<(), MapErrKind> {
        Ok(())
    }
}

impl Platform for CandidatePlatform {
    fn debug_write(&mut self, _bytes: &[u8]) {}

    fn exit(&mut self, _code: i32) -> ! {
        panic!("the search must not exit")
    }
}

struct NoApplier;

impl RelocApplier for NoApplier {
    fn write64(&mut self, _addr: u64, _val: u64) -> Result<(), ApplyError> {
        Err(ApplyError::OutOfRange)
    }

    fn write32(&mut self, _addr: u64, _val: u32) -> Result<(), ApplyError> {
        Err(ApplyError::OutOfRange)
    }

    fn read64(&self, _addr: u64) -> Option<u64> {
        None
    }

    fn call_ifunc(&mut self, _resolver: u64, _arg: &IfuncArg) -> Result<u64, ApplyError> {
        Err(ApplyError::OutOfRange)
    }

    fn tls_module_id(&self, _obj: ObjId) -> u64 {
        0
    }

    fn tls_static_offset(&mut self, _obj: ObjId) -> Result<i64, ApplyError> {
        Err(ApplyError::OutOfRange)
    }

    fn tls_desc_alloc(
        &mut self,
        _obj: ObjId,
        _sym_value: u64,
        _addend: i64,
    ) -> Result<TlsDesc, ApplyError> {
        Err(ApplyError::OutOfRange)
    }

    fn copy(&mut self, _dst: u64, _src: u64, _len: u64) -> Result<(), ApplyError> {
        Err(ApplyError::OutOfRange)
    }
}

fn search_loader() -> Loader<CandidatePlatform, SliceMem<'static>, NoApplier> {
    Loader::new(CandidatePlatform, SliceMem::new(0, &[]), NoApplier)
}

#[test]
fn a_missing_library_path_entry_is_skipped() {
    let mut loader = search_loader();
    assert!(loader.add_library_path(b"/missing"));
    assert!(loader.add_library_path(b"/present"));
    let found = loader
        .find_library_for(b"libx.so", None)
        .expect("search")
        .expect("found");
    assert_eq!(found.as_bytes(), b"/present/libx.so");
}

#[test]
fn every_missing_candidate_is_not_found() {
    let mut loader = search_loader();
    assert!(loader.add_library_path(b"/missing"));
    assert_eq!(loader.find_library_for(b"libx.so", None), Ok(None));
}

#[test]
fn a_name_preserves_its_bytes() {
    let name = Name::new(b"libc.so.1").expect("name");
    assert_eq!(name.as_bytes(), b"libc.so.1");
    assert!(!name.is_empty());
}

#[test]
fn an_empty_name_is_empty() {
    assert!(Name::empty().is_empty());
    assert!(Name::new(b"").expect("name").is_empty());
}

#[test]
fn the_w_x_and_textrel_messages_are_golden() {
    assert_eq!(
        LoadError::Elf(ElfError::BadSegment).text(),
        "segment is writable and executable"
    );
    assert_eq!(
        LoadError::Digest(DigestError::TextRel).text(),
        "text relocations not supported"
    );
    assert_eq!(
        LoadError::SecurePath.text(),
        "relative path refused in secure mode"
    );
    assert_eq!(
        LoadError::Tls(LayoutError::TooLarge).text(),
        "No space available for static Thread Local Storage"
    );
}

#[test]
fn the_golden_diagnostics_cover_every_suffix() {
    const GOLDEN: &str = include_str!("../tests/golden/dlerror.txt");
    for suffix in [
        "I/O error",
        "invalid ELF object",
        "invalid dynamic section",
        "segment is writable and executable",
        "text relocations not supported",
        "cannot map segment",
        "shared object not found",
        "too many loaded objects",
        "executable stack",
        "relocation failed",
        "No space available for static Thread Local Storage",
        "Tainted process refusing to run binary",
        "bad direct-execution arguments",
        "relative path refused in secure mode",
    ] {
        assert!(GOLDEN.lines().any(|line| line == suffix), "{suffix}");
    }
}

#[test]
fn errno_values_are_stable() {
    assert_eq!(LoadError::NotFound.errno(), 2);
    assert_eq!(LoadError::SecurePath.errno(), 1);
    assert_eq!(LoadError::Tainted.errno(), 1);
}
