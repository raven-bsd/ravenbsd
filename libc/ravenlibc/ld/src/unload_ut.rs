// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use crate::loadobj::{LoadedObject, MAX_DAGS, MAX_DEPS, MAX_NAMES, Name};
use crate::mapper::{LoaderFile, MapErrKind, MapSource, Mapped, Mapper, Prot};
use raven_libc_elf::{ApplyError, IfuncArg, ObjId, ObjView, RelocApplier, SliceMem, TlsDesc};

/// A platform that only records the ranges the loader releases.
#[derive(Default)]
struct GraphPlatform {
    releases: Vec<(u64, u64)>,
}

impl Mapper for GraphPlatform {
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

    fn release(&mut self, base: u64, len: u64) -> Result<(), MapErrKind> {
        self.releases.push((base, len));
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

impl Platform for GraphPlatform {
    fn debug_write(&mut self, _bytes: &[u8]) {}

    fn exit(&mut self, code: i32) -> ! {
        panic!("unexpected exit {code}")
    }
}

/// The graph test never relocates, so every applier operation is a hard failure.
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

/// One already-mapped object with the given name, base and direct dependencies.
fn object(name: &[u8], base: u64, deps: &[ObjId]) -> LoadedObject {
    let mut names = [Name::empty(); MAX_NAMES];
    names[0] = Name::new(name).expect("name");
    let mut dependencies = [ObjId(u32::MAX); MAX_DEPS];
    dependencies[..deps.len()].copy_from_slice(deps);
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
            rpath: None,
            runpath: None,
            symtab: 0,
            strtab: 0,
            strsz: 0,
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
            base,
            span: 0x1000,
            bias: 0,
        },
        names,
        name_count: 1,
        deps: dependencies,
        dep_count: deps.len(),
        dldags: [ObjId(u32::MAX); MAX_DAGS],
        dldag_count: 0,
        refcount: 0,
        nodelete: false,
        tls_offset: 0,
        tls_size: 0,
        tls_initialized: false,
        rpath: None,
        runpath: None,
        relocated: true,
        ifunc_done: true,
        fini_done: false,
        init_done: true,
        holdcount: 0,
        dl_open: false,
        main: false,
    }
}

fn graph_loader() -> Loader<GraphPlatform, SliceMem<'static>, NoApplier> {
    let mut loader = Loader::new(GraphPlatform::default(), SliceMem::new(0, &[]), NoApplier);
    loader.trust = true;
    loader
}

fn dep_ids(loader: &Loader<GraphPlatform, SliceMem<'static>, NoApplier>, id: ObjId) -> Vec<ObjId> {
    loader
        .object(id)
        .map(|object| object.deps[..object.dep_count].to_vec())
        .unwrap_or_default()
}

#[test]
fn dlclose_keeps_a_dependency_of_a_live_object() {
    let mut loader = graph_loader();
    let b = loader.insert(object(b"libb.so", 0x2000, &[])).expect("b");
    let a = loader.insert(object(b"liba.so", 0x1000, &[b])).expect("a");

    // A -> B. Opening the graph takes one reference over the whole closure.
    let opened = loader.dlopen_new(b"liba.so", 0).expect("open a");
    assert_eq!(opened.id, a);
    assert_eq!(dep_ids(&loader, a), vec![b]);

    // A direct handle on B is not the only reason B is resident.
    assert_eq!(loader.dlopen_new(b"libb.so", 0).expect("open b").id, b);
    let plan = loader.dlclose_prepare(b).expect("close b");
    assert!(!plan.unload, "B is still referenced by the live A closure");
    loader.dlclose_finish(plan);
    assert!(loader.object(b).is_some(), "B stays mapped for A");
    assert_eq!(dep_ids(&loader, a), vec![b], "A still resolves B");

    // Closing A reclaims A and then B, dependents first.
    let plan = loader.dlclose_prepare(a).expect("close a");
    assert!(plan.unload, "the last A reference is gone");
    loader.dlclose_finish(plan);
    assert!(loader.object(a).is_none(), "A unloaded");
    assert!(loader.object(b).is_none(), "B unloaded with A");
    assert_eq!(
        loader.platform.releases,
        vec![(0x1000, 0x1000), (0x2000, 0x1000)],
        "unload is dependency-ordered: dependent before dependency"
    );
    assert_eq!(loader.count, 0, "the object table returns to baseline");

    // A dependency loaded only for a root is reclaimed with that root.
    let d = loader.insert(object(b"libd.so", 0x4000, &[])).expect("d");
    let c = loader.insert(object(b"libc.so", 0x3000, &[d])).expect("c");
    assert_eq!(loader.dlopen_new(b"libc.so", 0).expect("open c").id, c);
    let plan = loader.dlclose_prepare(c).expect("close c");
    assert!(plan.unload);
    loader.dlclose_finish(plan);
    assert!(loader.object(c).is_none(), "unused root reclaimed");
    assert!(loader.object(d).is_none(), "unused dependency reclaimed");
    assert_eq!(loader.count, 0, "no stranded object");
    assert_eq!(
        loader.platform.releases,
        vec![
            (0x1000, 0x1000),
            (0x2000, 0x1000),
            (0x3000, 0x1000),
            (0x4000, 0x1000),
        ],
        "the second graph also unloads dependents first"
    );
}
