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

/// A platform that serves one in-memory ELF image and records every read.
struct HeaderPlatform {
    image: Vec<u8>,
    reads: Vec<(u64, usize)>,
    log: Vec<u8>,
}

impl Mapper for HeaderPlatform {
    fn open(&mut self, _path: &[u8]) -> Result<LoaderFile, MapErrKind> {
        Ok(LoaderFile {
            handle: 1,
            id: FileId::default(),
        })
    }

    fn read(
        &mut self,
        _file: &LoaderFile,
        offset: u64,
        buf: &mut [u8],
    ) -> Result<usize, MapErrKind> {
        self.reads.push((offset, buf.len()));
        let start = usize::try_from(offset).map_err(|_| MapErrKind::Inval)?;
        let available = self.image.len().saturating_sub(start).min(buf.len());
        if let (Some(source), Some(target)) = (
            self.image.get(start..start.saturating_add(available)),
            buf.get_mut(..available),
        ) {
            target.copy_from_slice(source);
        }
        Ok(available)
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

impl Platform for HeaderPlatform {
    fn debug_write(&mut self, bytes: &[u8]) {
        self.log.extend_from_slice(bytes);
    }
    fn exit(&mut self, code: i32) -> ! {
        panic!("unexpected exit {code}")
    }
}

fn put_u16(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

fn program_header(bytes: &mut [u8], at: usize, p_type: u32, flags: u32) {
    put_u32(bytes, at, p_type);
    put_u32(bytes, at + 4, flags);
    put_u64(bytes, at + 8, 0);
    put_u64(bytes, at + 16, 0x1000);
    put_u64(bytes, at + 24, 0);
    put_u64(bytes, at + 32, 0x1000);
    put_u64(bytes, at + 40, 0x1000);
    put_u64(bytes, at + 48, 0x1000);
}

/// An ELF image with `phnum` load headers at `phoff`.
fn elf_image(phoff: u64, phnum: u16, len: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; len];
    bytes[..4].copy_from_slice(b"\x7fELF");
    bytes[4] = 2;
    bytes[5] = 1;
    bytes[6] = 1;
    put_u16(&mut bytes, 16, 3);
    put_u16(&mut bytes, 18, 62);
    put_u32(&mut bytes, 20, 1);
    put_u64(&mut bytes, 24, 0);
    put_u64(&mut bytes, 32, phoff);
    put_u16(&mut bytes, 54, 56);
    put_u16(&mut bytes, 56, phnum);
    let start = usize::try_from(phoff).expect("phoff");
    for index in 0..usize::from(phnum) {
        program_header(&mut bytes, start + index * 56, 1, 5);
    }
    bytes
}

fn header_loader(
    image: Vec<u8>,
) -> (
    Loader<HeaderPlatform, SliceMem<'static>, NoApplier>,
    LoaderFile,
) {
    let loader = Loader::new(
        HeaderPlatform {
            image,
            reads: Vec::new(),
            log: Vec::new(),
        },
        SliceMem::new(0, &[]),
        NoApplier,
    );
    (
        loader,
        LoaderFile {
            handle: 1,
            id: FileId::default(),
        },
    )
}

#[test]
fn the_header_and_all_program_headers_are_one_read_when_they_fit_the_first_page() {
    let image = elf_image(64, 2, 4096);
    let (mut loader, file) = header_loader(image);
    let headers = loader.read_elf_headers(&file).expect("headers");
    assert_eq!(headers.count, 2);
    assert_eq!(headers.reads, 1);
    assert_eq!(headers.phdrs[0].p_type, 1);
    assert_eq!(headers.phdrs[1].p_type, 1);
    assert_eq!(loader.platform.reads, vec![(0, 4096)]);
}

#[test]
fn an_out_of_page_program_header_table_is_one_additional_read() {
    let image = elf_image(4096, 2, 8192);
    let (mut loader, file) = header_loader(image);
    let headers = loader.read_elf_headers(&file).expect("headers");
    assert_eq!(headers.count, 2);
    assert_eq!(headers.reads, 2);
    assert_eq!(loader.platform.reads, vec![(0, 4096), (4096, 112)]);
}

#[test]
fn map_counters_separate_shared_text_private_boundaries_and_bss() {
    let (mut loader, _) = header_loader(Vec::new());
    loader.debug = DebugWords(DebugWords::FILES);
    let mut bytes = elf_image(64, 1, 4096);
    put_u64(&mut bytes, 64 + 32, 0x2100);
    put_u64(&mut bytes, 64 + 40, 0x4000);
    let phdr = Phdr::parse(&bytes[64..120]).expect("phdr");
    let plan = plan_segments(&[phdr], 4096).expect("plan");
    for (name, source) in [
        (b"/usr/lib/test.so".as_slice(), "file"),
        (b"/usr/lib/libc.so.1".as_slice(), "initfs"),
    ] {
        loader.report_map_line(&plan, 1, name, source, 0x7000);
        let line = core::str::from_utf8(&loader.platform.log).expect("line");
        for field in [
            "file_bytes=8192",
            "copy_bytes=256",
            "boundary_pages=1",
            "bss_bytes=4096",
            "base=0x7000",
            &format!("source={source}"),
        ] {
            assert!(line.contains(field), "{line}");
        }
        let cow = if source == "initfs" { 4096 } else { 0 };
        assert!(
            line.contains(&format!("bootstrap_cow_bytes={cow}")),
            "{line}"
        );
        loader.platform.log.clear();
    }
}

#[test]
fn phdr_must_reference_the_table_in_a_readable_file_segment() {
    use raven_libc_elf::consts::PT_PHDR;
    let mut bytes = elf_image(64, 2, 4096);
    program_header(&mut bytes, 120, PT_PHDR, 4);
    let (mut loader, file) = header_loader(bytes);
    let mut headers = loader.read_elf_headers(&file).unwrap();
    assert!(headers.table_vaddr().is_err());
    headers.phdrs[1].p_vaddr = 0x1040;
    assert_eq!(headers.table_vaddr().unwrap(), 0x1040);
    headers.phdrs[1].p_type = 0;
    assert_eq!(headers.table_vaddr().unwrap(), 0x1040);
    headers.phdrs[0].p_filesz = 64 + 111;
    assert!(headers.table_vaddr().is_err());
    headers.phdrs[0].p_filesz = 4096;
    headers.phdrs[0].p_flags = 1;
    assert!(headers.table_vaddr().is_err());
}

#[test]
fn a_short_program_table_and_excess_headers_are_rejected() {
    for mut bytes in [elf_image(4096, 2, 8192), elf_image(64, 17, 4096)] {
        if bytes.len() == 8192 {
            bytes.truncate(4096 + 56);
        }
        let (mut loader, file) = header_loader(bytes);
        assert!(loader.read_elf_headers(&file).is_err());
    }
}

#[test]
fn a_truncated_elf_header_is_an_error() {
    let (mut loader, file) = header_loader(vec![0u8; 32]);
    assert!(matches!(
        loader.read_elf_headers(&file),
        Err(LoadError::Elf(_))
    ));
}

#[test]
fn a_running_constructor_is_not_published_to_another_thread() {
    let (mut loader, id) = loader_with_object(SEARCH_TEXT, b"/present/ref.so", None);
    assert_eq!(loader.init_action(id, 0x1000), InitAction::Run);
    assert_eq!(
        loader.init_action(id, 0x1000),
        InitAction::Reentered,
        "the owning thread's recursive dlopen must return the handle without waiting"
    );
    assert_eq!(
        loader.init_action(id, 0x2000),
        InitAction::Wait,
        "another thread must wait for the constructor to finish"
    );
    loader.finish_init(id);
    assert_eq!(loader.init_action(id, 0x2000), InitAction::Done);
}

#[test]
fn a_completed_constructor_is_not_run_again() {
    let (mut loader, id) = loader_with_object(SEARCH_TEXT, b"/present/ref.so", None);
    assert_eq!(loader.init_action(id, 0x1000), InitAction::Run);
    loader.finish_init(id);
    assert_eq!(loader.init_action(id, 0x2000), InitAction::Done);
    assert_eq!(loader.init_action(id, 0x1000), InitAction::Done);
}

#[test]
fn startup_constructor_runs_with_tls_and_child_state_ready() {
    // The target proof is the `ctor-ready` qtest: the dependency constructor observes the
    // installed TLS, the inherited descriptor and the spawn signal mask. The host-visible
    // contract is the list libc start receives: dependencies first, the main program excluded
    // (its arrays run after the loader pass), and only the loader's real objects.
    let (mut loader, main) = loader_with_object(SEARCH_TEXT, b"/present/main", None);
    let dependency = loader
        .insert(reference_object(
            b"/present/libdep.so",
            None,
            None,
            SEARCH_TEXT.len(),
        ))
        .expect("dependency");
    let dependent = loader
        .insert(reference_object(
            b"/present/libdependent.so",
            None,
            None,
            SEARCH_TEXT.len(),
        ))
        .expect("dependent");
    if let Some(object) = loader.object_mut(dependent) {
        object.deps[0] = dependency;
        object.dep_count = 1;
    }
    if let Some(object) = loader.object_mut(main) {
        object.deps[0] = dependent;
        object.dep_count = 1;
        object.main = true;
    }
    loader.scope.main = main;
    let order = loader
        .initial_order()
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    let dependency_at = order.iter().position(|id| *id == dependency);
    let dependent_at = order.iter().position(|id| *id == dependent);
    let main_at = order.iter().position(|id| *id == main);
    assert!(
        dependency_at < dependent_at && dependent_at < main_at,
        "the startup pass must list dependencies before dependents and the main object last"
    );
    assert_eq!(
        order.last(),
        Some(&main),
        "the main object is the last entry; the loader pass skips it for libc start"
    );
}

#[test]
fn an_unloaded_slot_has_no_initialiser() {
    let (mut loader, _) = loader_with_object(SEARCH_TEXT, b"/present/ref.so", None);
    assert_eq!(loader.init_action(ObjId(60), 0x1000), InitAction::NotLoaded);
}
