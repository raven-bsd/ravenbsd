// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use crate::loadobj::{LoadedObject, MAX_DAGS, MAX_DEPS, MAX_NAMES};
use crate::mapper::{LoaderFile, MapErrKind, MapSource, Mapped, Mapper, Prot};
use raven_libc_elf::{
    ApplyError, IfuncArg, ObjView, RelocApplier, Scope, SliceMem, SysvHash, TlsDesc,
};

/// One image with a global IFUNC and a global TLS definition.
///
/// SysV layout: `nbucket = 1`, `nchain = 3`, bucket 0 -> symbol 1, chain 1 -> 2 -> 0.
const HASH: u64 = 0x1000;
const SYMTAB: u64 = 0x2000;
const STRTAB: u64 = 0x3000;
const BIAS: u64 = 0x1000;
const IFUNC_VALUE: u64 = 0x1200;
const TLS_VALUE: u64 = 0x20;
const IFUNC_RESULT: usize = 0x7bad_c0de;
const TLS_OFFSET: usize = 0x100;

fn put_u32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

fn image() -> Vec<u8> {
    let mut bytes = vec![0u8; 0x4000];
    put_u32(&mut bytes, HASH as usize, 1);
    put_u32(&mut bytes, HASH as usize + 4, 3);
    put_u32(&mut bytes, HASH as usize + 8, 1);
    put_u32(&mut bytes, HASH as usize + 12, 0);
    put_u32(&mut bytes, HASH as usize + 16, 2);
    put_u32(&mut bytes, HASH as usize + 20, 0);
    // Symbol 1: global IFUNC `ifunc_sym`.
    let first = SYMTAB as usize + 24;
    put_u32(&mut bytes, first, 1);
    bytes[first + 4] = (1 << 4) | raven_libc_elf::consts::STT_GNU_IFUNC;
    bytes[first + 5] = 0;
    bytes[first + 6..first + 8].copy_from_slice(&1u16.to_le_bytes());
    put_u64(&mut bytes, first + 8, IFUNC_VALUE);
    put_u64(&mut bytes, first + 16, 0x10);
    // Symbol 2: global TLS object `tls_sym` at offset 0x20 in its module.
    let second = SYMTAB as usize + 48;
    put_u32(&mut bytes, second, 11);
    bytes[second + 4] = (1 << 4) | raven_libc_elf::consts::STT_TLS;
    bytes[second + 5] = 0;
    bytes[second + 6..second + 8].copy_from_slice(&1u16.to_le_bytes());
    put_u64(&mut bytes, second + 8, TLS_VALUE);
    put_u64(&mut bytes, second + 16, 4);
    bytes[STRTAB as usize..STRTAB as usize + 19].copy_from_slice(b"\0ifunc_sym\0tls_sym\0");
    bytes
}

struct TestPlatform;

impl Mapper for TestPlatform {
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

impl Platform for TestPlatform {
    fn debug_write(&mut self, _bytes: &[u8]) {}

    fn exit(&mut self, code: i32) -> ! {
        panic!("unexpected exit {code}")
    }
}

/// A host applier whose IFUNC resolver returns one fixed callable address.
struct TestApplier {
    last_resolver: u64,
}

impl RelocApplier for TestApplier {
    fn write64(&mut self, _addr: u64, _val: u64) -> Result<(), ApplyError> {
        Err(ApplyError::OutOfRange)
    }

    fn write32(&mut self, _addr: u64, _val: u32) -> Result<(), ApplyError> {
        Err(ApplyError::OutOfRange)
    }

    fn read64(&self, _addr: u64) -> Option<u64> {
        None
    }

    fn call_ifunc(&mut self, resolver: u64, _arg: &IfuncArg) -> Result<u64, ApplyError> {
        self.last_resolver = resolver;
        Ok(IFUNC_RESULT as u64)
    }

    fn tls_module_id(&self, _obj: ObjId) -> u64 {
        1
    }

    fn tls_static_offset(&mut self, _obj: ObjId) -> Result<i64, ApplyError> {
        Ok(TLS_OFFSET as i64)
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

fn loaded_object() -> LoadedObject {
    let mut names = [Name::empty(); MAX_NAMES];
    names[0] = Name::new(b"libifunc.so").expect("name");
    LoadedObject {
        view: ObjView {
            bias: BIAS,
            phdr: (0, 0),
            segments: Vec::new(),
            dynamic: 0,
            tls: Some(raven_libc_elf::TlsTemplate {
                vaddr: 0,
                filesz: 0,
                memsz: 0x40,
                align: 16,
            }),
            relro: None,
            eh_frame: None,
            gnu_stack_exec: false,
            needed: Vec::new(),
            soname: None,
            rpath: None,
            runpath: None,
            symtab: SYMTAB,
            strtab: STRTAB,
            strsz: 19,
            dynsymcount: 3,
            hash_sysv: Some(SysvHash {
                nbucket: 1,
                nchain: 3,
                addr: HASH,
            }),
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
            span: 0x4000,
            bias: BIAS,
        },
        names,
        name_count: 1,
        deps: [ObjId(u32::MAX); MAX_DEPS],
        dep_count: 0,
        dldags: [ObjId(u32::MAX); MAX_DAGS],
        dldag_count: 0,
        refcount: 0,
        nodelete: false,
        tls_offset: TLS_OFFSET,
        tls_size: 0x40,
        tls_initialized: true,
        rpath: None,
        runpath: None,
        relocated: true,
        ifunc_done: true,
        fini_done: false,
        init_done: true,
        holdcount: 0,
        dl_open: false,
        main: true,
    }
}

fn loader() -> (Loader<TestPlatform, SliceMem<'static>, TestApplier>, ObjId) {
    let bytes: &'static [u8] = Box::leak(image().into_boxed_slice());
    let mut loader = Loader::new(
        TestPlatform,
        SliceMem::new(0, bytes),
        TestApplier { last_resolver: 0 },
    );
    let id = loader.insert(loaded_object()).expect("insert");
    loader.scope = Scope::new(id);
    (loader, id)
}

/// The host instance of the `TLSDESC` ledger: the target table lives in `raw::memview`.
static TEST_TLS_DESC_LEDGER: TlsDescLedger = TlsDescLedger::new();

pub(super) fn test_tls_desc_ledger() -> &'static TlsDescLedger {
    &TEST_TLS_DESC_LEDGER
}

fn insert_library(
    loader: &mut Loader<TestPlatform, SliceMem<'static>, TestApplier>,
    name: &[u8],
    tls: bool,
    nodelete: bool,
) -> ObjId {
    let mut object = loaded_object();
    object.main = false;
    object.nodelete = nodelete;
    object.names[0] = Name::new(name).expect("name");
    if !tls {
        object.view.tls = None;
    }
    loader.insert(object).expect("insert library")
}

fn thread_local_address(thread_pointer: usize, arch: raven_libc_elf::Arch) -> usize {
    thread_pointer
        .wrapping_add(crate::tls::desc_argument(arch, TLS_VALUE, 0, TLS_OFFSET as i64) as usize)
}

#[test]
fn tls_address_uses_the_calling_thread_pointer() {
    let (loader, _) = loader();
    let arch = loader.arch;
    let thread_pointer = 0x7000_0000usize;
    let address = resolve_tls_address(thread_pointer, arch, TLS_VALUE, TLS_OFFSET)
        .expect("thread-local address");
    assert_eq!(address, thread_local_address(thread_pointer, arch));
    assert_ne!(
        address,
        resolve_tls_address(0, arch, TLS_VALUE, TLS_OFFSET).unwrap()
    );
}

#[test]
fn dlsym_invokes_ifunc_and_returns_thread_local_address() {
    let (mut loader, id) = loader();
    let arch = loader.arch;
    let expected_tls = thread_local_address(0, arch);
    let symbols = (
        loader.dlsym(None, b"ifunc_sym", 0),
        loader.dlsym(None, b"tls_sym", 0),
    );
    assert_eq!(
        symbols,
        (Some(IFUNC_RESULT), Some(expected_tls)),
        "dlsym must return the IFUNC result and the calling thread's TLS address"
    );
    assert_eq!(
        loader.applier.last_resolver,
        BIAS + IFUNC_VALUE,
        "the IFUNC definition address is the resolver"
    );
    assert_eq!(loader.dlsym(Some(id), b"tls_sym", 0), Some(expected_tls));
}

#[test]
fn dlvsym_invokes_ifunc_and_returns_thread_local_address() {
    let (mut loader, id) = loader();
    let arch = loader.arch;
    let expected_tls = thread_local_address(0, arch);
    let symbols = (
        loader.dlvsym(None, b"ifunc_sym", b"VER_1"),
        loader.dlvsym(None, b"tls_sym", b"VER_1"),
    );
    assert_eq!(
        symbols,
        (Some(IFUNC_RESULT), Some(expected_tls)),
        "dlvsym must return the IFUNC result and the calling thread's TLS address"
    );
    assert_eq!(
        loader.dlvsym(Some(id), b"tls_sym", b"VER_1"),
        Some(expected_tls)
    );
}

#[test]
fn tlsdesc_slot_outlives_a_retained_object_close() {
    let ledger = &TEST_TLS_DESC_LEDGER;
    ledger.release_not_in(0);
    let (mut loader, _main) = loader();
    let retained = insert_library(&mut loader, b"libretained.so", true, true);
    let plain = insert_library(&mut loader, b"libplain.so", false, false);
    assert_eq!(
        loader
            .dlopen_new(b"libretained.so", 0)
            .expect("open retained library")
            .id,
        retained
    );
    assert_eq!(
        loader
            .dlopen_new(b"libplain.so", 0)
            .expect("open plain library")
            .id,
        plain
    );
    // The target relocator reserves one slot per relocated descriptor; the test models the
    // resulting ownership directly so the close/reopen decisions are observable on the host.
    let retained_slot = ledger.reserve(retained).expect("retained slot");
    let plain_slot = ledger.reserve(plain).expect("plain slot");
    assert_ne!(
        retained_slot, plain_slot,
        "independent modules keep distinct slots"
    );

    let plan = loader.dlclose_prepare(retained).expect("close plan");
    loader.dlclose_finish(plan);
    assert!(
        loader.object(retained).is_some(),
        "a TLS object stays mapped after its last direct close"
    );
    assert!(
        !plan.retire_tls,
        "closing the last direct handle of a retained object must not return its TLSDESC slots"
    );
    assert_eq!(
        ledger.owners[retained_slot].load(Ordering::Acquire),
        retained.0,
        "the retained object keeps its descriptor slot"
    );

    // Reopening a retained object takes the already-loaded path; it must still own its slot.
    assert_eq!(
        loader
            .dlopen_new(b"libretained.so", 0)
            .expect("reopen retained library")
            .id,
        retained
    );
    assert_ne!(
        ledger.reserve(ObjId(63)),
        Some(retained_slot),
        "a reopen must not hand the retained object's slot to another module"
    );

    // An object that really unloads returns its slot.
    let plan = loader.dlclose_prepare(plain).expect("close plain plan");
    loader.dlclose_finish(plan);
    assert!(
        loader.object(plain).is_none(),
        "an unreferenced plain object unloads"
    );
    assert_eq!(
        ledger.owners[plain_slot].load(Ordering::Acquire),
        NO_TLS_DESC_OWNER,
        "an unloaded object returns its descriptor slot"
    );
}

#[test]
fn a_reserved_descriptor_is_owned_until_it_is_released() {
    let ledger = TlsDescLedger::new();
    let first = ledger.reserve(ObjId(41)).expect("first descriptor");
    let second = ledger.reserve(ObjId(42)).expect("second descriptor");
    assert_ne!(first, second);
    assert_eq!(ledger.owners[first].load(Ordering::Acquire), ObjId(41).0);
    assert_eq!(ledger.owners[second].load(Ordering::Acquire), ObjId(42).0);
    ledger.release(ObjId(41));
    assert_eq!(
        ledger.owners[first].load(Ordering::Acquire),
        NO_TLS_DESC_OWNER
    );
    assert_eq!(ledger.owners[second].load(Ordering::Acquire), ObjId(42).0);
}

#[test]
fn a_failed_load_releases_only_the_descriptors_of_the_new_objects() {
    let ledger = TlsDescLedger::new();
    let kept = ledger.reserve(ObjId(10)).expect("kept descriptor");
    let failed = ledger.reserve(ObjId(11)).expect("failed descriptor");
    ledger.release_not_in(1u64 << 10);
    assert_eq!(ledger.owners[kept].load(Ordering::Acquire), ObjId(10).0);
    assert_eq!(
        ledger.owners[failed].load(Ordering::Acquire),
        NO_TLS_DESC_OWNER
    );
}

#[test]
fn dlopen_initialises_an_already_loaded_uninitialised_object() {
    let (mut loader, _) = loader();
    let id = insert_library(&mut loader, b"libpending.so", false, false);
    if let Some(object) = loader.object_mut(id) {
        object.init_done = false;
    }
    let outcome = loader
        .dlopen_new(b"libpending.so", RTLD_NOW)
        .expect("dlopen");
    assert_eq!(outcome.id, id);
    assert!(
        outcome.init.iter().flatten().any(|entry| *entry == id),
        "FreeBSD dlopen_object must initialise an already loaded, uninitialised object"
    );
}

#[test]
fn the_descriptor_budget_is_bounded_and_reusable() {
    let ledger = TlsDescLedger::new();
    let mut slots = Vec::new();
    for index in 0..MAX_TLS_DESCRIPTORS {
        slots.push(
            ledger
                .reserve(ObjId(200 + index as u32))
                .expect("budget slot"),
        );
    }
    assert_eq!(slots.len(), 64);
    assert_eq!(ledger.reserve(ObjId(999)), None);
    ledger.release(ObjId(200));
    assert!(ledger.reserve(ObjId(999)).is_some());
}
