// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use crate::mapper::{FileId, MapSource, Mapper, Prot};
use raven_libc_elf::{ApplyError, IfuncArg, RelocApplier, TlsDesc};

/// The one search string the fake object points at (rpath/runpath offset zero).
const SEARCH_TEXT: &[u8] = b"/missing:/present\0";
/// The main program path used by the `$ORIGIN` test below.
const MAIN_PATH: &[u8] = b"/tmp/s944/s944-main";
/// The `$ORIGIN` run path; `origin_of` must expand it before the open.
const ORIGIN_TEXT: &[u8] = b"$ORIGIN/lib\0";

/// A mapper that records every open and only opens the second candidate.
struct SearchPlatform {
    opens: Vec<Vec<u8>>,
    next_handle: u32,
}

impl SearchPlatform {
    fn new() -> Self {
        Self {
            opens: Vec::new(),
            next_handle: 0,
        }
    }
}

impl Mapper for SearchPlatform {
    fn open(&mut self, path: &[u8]) -> Result<LoaderFile, MapErrKind> {
        self.opens.push(path.to_vec());
        let found = path == b"/present/libtest.so".as_slice()
            || path == b"/tmp/s944/lib/libtest.so".as_slice();
        if !found {
            return Err(MapErrKind::NoEnt);
        }
        self.next_handle = self.next_handle.saturating_add(1);
        Ok(LoaderFile {
            handle: self.next_handle,
            id: FileId::default(),
        })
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
        Err(MapErrKind::NoSys)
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
        Err(MapErrKind::NoSys)
    }

    fn protect(&mut self, _addr: u64, _len: u64, _prot: Prot) -> Result<(), MapErrKind> {
        Ok(())
    }
}

impl Platform for SearchPlatform {
    fn debug_write(&mut self, _bytes: &[u8]) {}
    fn exit(&mut self, code: i32) -> ! {
        panic!("unexpected exit {code}")
    }
}

/// A relocation applier that is never reached by these search tests.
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
        Err(ApplyError::Resolver)
    }
    fn tls_module_id(&self, _obj: ObjId) -> u64 {
        0
    }
    fn tls_static_offset(&mut self, _obj: ObjId) -> Result<i64, ApplyError> {
        Err(ApplyError::NoTlsSpace)
    }
    fn tls_desc_alloc(
        &mut self,
        _obj: ObjId,
        _sym_value: u64,
        _addend: i64,
    ) -> Result<TlsDesc, ApplyError> {
        Err(ApplyError::NoTlsSpace)
    }
    fn copy(&mut self, _dst: u64, _src: u64, _len: u64) -> Result<(), ApplyError> {
        Err(ApplyError::BadCopy)
    }
}

/// One reference object with a single search string at offset zero.
fn reference_object(
    path: &[u8],
    rpath: Option<u32>,
    runpath: Option<u32>,
    strsz: usize,
) -> LoadedObject {
    let mut names = [Name::empty(); MAX_NAMES];
    names[0] = Name::new(path).expect("path");
    LoadedObject {
        view: ObjView {
            bias: 0,
            phdr: (0, 0),
            segments: Vec::new(),
            dynamic: 0,
            tls: None,
            relro: None,
            eh_frame: None,
            gnu_stack_exec: false,
            needed: Vec::new(),
            soname: None,
            rpath,
            runpath,
            symtab: 0,
            strtab: 0x1000,
            strsz: u64::try_from(strsz).expect("strsz"),
            dynsymcount: 0,
            hash_sysv: None,
            hash_gnu: None,
            versym: None,
            verdef: None,
            verneed: None,
            rela: (0, 0),
            plt_rela: (0, 0),
            relr: (0, 0),
            init: 0,
            fini: 0,
            init_array: (0, 0),
            fini_array: (0, 0),
            preinit_array: (0, 0),
            flags: 0,
            flags1: 0,
            symbolic: false,
            bind_now: false,
            debug_slot: None,
            names: Vec::new(),
        },
        mapped: Mapped {
            base: 0,
            span: 0,
            bias: 0,
        },
        names,
        name_count: 1,
        deps: [ObjId(u32::MAX); MAX_DEPS],
        dep_count: 0,
        dldags: [ObjId(u32::MAX); MAX_DAGS],
        dldag_count: 0,
        refcount: 0,
        nodelete: false,
        tls_offset: 0,
        tls_size: 0,
        tls_initialized: false,
        rpath,
        runpath,
        relocated: false,
        ifunc_done: false,
        fini_done: false,
        init_done: false,
        holdcount: 0,
        dl_open: false,
        main: false,
    }
}

fn loader_with_object(
    text: &'static [u8],
    path: &[u8],
    rpath: Option<u32>,
) -> (Loader<SearchPlatform, SliceMem<'static>, NoApplier>, ObjId) {
    let mut loader = Loader::new(
        SearchPlatform::new(),
        SliceMem::new(0x1000, text),
        NoApplier,
    );
    loader.trust = true;
    let id = loader
        .insert(reference_object(path, rpath, None, text.len()))
        .expect("insert");
    (loader, id)
}

#[test]
fn search_continues_after_a_failed_open() {
    let (mut loader, id) = loader_with_object(SEARCH_TEXT, b"/present/ref.so", Some(0));
    let found = loader
        .find_library_for(b"libtest.so", Some(id))
        .expect("search")
        .expect("found");
    assert_eq!(found.as_bytes(), b"/present/libtest.so");
}

#[test]
fn origin_is_expanded_before_the_open() {
    let (mut loader, id) = loader_with_object(ORIGIN_TEXT, MAIN_PATH, Some(0));
    let found = loader
        .find_library_for(b"libtest.so", Some(id))
        .expect("search")
        .expect("found");
    assert_eq!(found.as_bytes(), b"/tmp/s944/lib/libtest.so");
}

#[test]
fn search_returns_the_handle_it_opened() {
    let (mut loader, id) = loader_with_object(SEARCH_TEXT, b"/present/ref.so", Some(0));
    let (path, file) = loader
        .search_open(b"libtest.so", Some(id))
        .expect("search")
        .expect("found");
    assert_eq!(path.as_bytes(), b"/present/libtest.so");
    assert_eq!(file.handle, 1);
    assert_eq!(
        loader.platform.opens,
        vec![
            b"/missing/libtest.so".to_vec(),
            b"/present/libtest.so".to_vec(),
        ]
    );
}

#[test]
fn secure_search_refuses_a_relative_name_before_opening() {
    let mut loader = Loader::new(
        SearchPlatform::new(),
        SliceMem::new(0x1000, SEARCH_TEXT),
        NoApplier,
    );
    loader.trust = false;
    assert_eq!(
        loader.find_library_for(b"./libtest.so", None),
        Err(LoadError::SecurePath)
    );
    assert!(loader.platform.opens.is_empty());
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
