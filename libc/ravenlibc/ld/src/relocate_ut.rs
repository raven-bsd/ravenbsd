// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use crate::loadobj::{LoadedObject, MAX_DAGS, MAX_DEPS, MAX_NAMES, Name};
use crate::mapper::Mapped;
use raven_libc_elf::{ObjView, SliceMem};

const HASH: u64 = 0x1000;
const HASH_INDEX: usize = 0x1000;
const SYMTAB: u64 = 0x2000;
const SYMTAB_INDEX: usize = 0x2000;
const STRTAB: u64 = 0x3000;
const STRTAB_INDEX: usize = 0x3000;

fn put_u16(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

/// A symbol table with one local function and one weak undefined reference.
fn image() -> Vec<u8> {
    let mut bytes = vec![0u8; 0x4000];
    // SysV hash: one bucket pointing at the weak undefined symbol, then an empty chain.
    put_u32(&mut bytes, HASH_INDEX, 1);
    put_u32(&mut bytes, HASH_INDEX + 4, 2);
    put_u32(&mut bytes, HASH_INDEX + 8, 1);
    put_u32(&mut bytes, HASH_INDEX + 12, 0);
    // Sym 0: local function at st_value 0x1234, size 0x10.
    let first = SYMTAB_INDEX;
    put_u32(&mut bytes, first, 0);
    bytes[first + 4] = (STB_LOCAL << 4) | 2;
    put_u16(&mut bytes, first + 6, 1);
    put_u64(&mut bytes, first + 8, 0x1234);
    put_u64(&mut bytes, first + 16, 0x10);
    // Sym 1: weak undefined "missing" (st_name 1).
    let second = SYMTAB_INDEX + 24;
    put_u32(&mut bytes, second, 1);
    bytes[second + 4] = raven_libc_elf::consts::STB_WEAK << 4;
    put_u16(&mut bytes, second + 6, 0);
    bytes[STRTAB_INDEX..STRTAB_INDEX + 9].copy_from_slice(b"\0missing\0");
    bytes
}

fn loaded(name: &[u8], view: ObjView) -> LoadedObject {
    let mut names = [Name::empty(); MAX_NAMES];
    names[0] = Name::new(name).expect("name");
    LoadedObject {
        view,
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
        rpath: None,
        runpath: None,
        relocated: false,
        ifunc_done: false,
        fini_done: false,
        init_done: false,
        holdcount: 0,
        dl_open: false,
        main: false,
    }
}

fn object() -> LoadedObject {
    loaded(
        b"libcache.so",
        ObjView {
            bias: 0x1000,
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
            symtab: SYMTAB,
            strtab: STRTAB,
            strsz: 9,
            dynsymcount: 2,
            hash_sysv: Some(raven_libc_elf::SysvHash {
                nbucket: 1,
                nchain: 2,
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
    )
}

// One versioned image: a referencing object that requires VER_1 (present) and VER_3
// (absent), and a dependency that defines foo@VER_1 (hidden, index 2) and the default
// foo@@VER_2 (index 3).
const VREF_HASH: usize = 0x8000;
const VREF_SYMTAB: usize = 0x9000;
const VREF_STRTAB: usize = 0xa000;
const VREF_VERSYM: usize = 0xb000;
const VREF_VERNEED: usize = 0xb100;
const VDEP_HASH: usize = 0xc000;
const VDEP_SYMTAB: usize = 0xd000;
const VDEP_STRTAB: usize = 0xe000;
const VDEP_VERSYM: usize = 0xe800;
const VDEP_VERDEF: usize = 0xe900;

const VREF_FOO_NAME: u32 = 1;
const VREF_FILE_NAME: u32 = 5;
const VREF_VER_1_NAME: u32 = 17;
const VREF_VER_3_NAME: u32 = 23;
const VDEP_FOO_NAME: u32 = 1;
const VDEP_VER_1_NAME: u32 = 5;
const VDEP_VER_2_NAME: u32 = 11;

fn versioned_image() -> Vec<u8> {
    let mut bytes = vec![0u8; 0x10000];

    bytes[VREF_STRTAB..VREF_STRTAB + 29].copy_from_slice(b"\0foo\0libdep.so.1\0VER_1\0VER_3\0");
    bytes[VDEP_STRTAB..VDEP_STRTAB + 17].copy_from_slice(b"\0foo\0VER_1\0VER_2\0");

    // Both SysV tables have one bucket; the dependency chains symbol 1 to symbol 2.
    for hash in [VREF_HASH, VDEP_HASH] {
        put_u32(&mut bytes, hash, 1);
        put_u32(&mut bytes, hash + 4, 3);
        put_u32(&mut bytes, hash + 8, 1);
        put_u32(&mut bytes, hash + 12, 0);
        put_u32(&mut bytes, hash + 16, 0);
        put_u32(&mut bytes, hash + 20, 0);
    }
    put_u32(&mut bytes, VDEP_HASH + 16, 2);

    // The reference is two strong undefined references to "foo".
    for index in [1usize, 2] {
        let at = VREF_SYMTAB + index * 24;
        put_u32(&mut bytes, at, VREF_FOO_NAME);
        bytes[at + 4] =
            (raven_libc_elf::consts::STB_GLOBAL << 4) | raven_libc_elf::consts::STT_FUNC;
        put_u16(&mut bytes, at + 6, raven_libc_elf::consts::SHN_UNDEF);
    }
    // DT_VERSYM: symbol 1 requires VER_1, symbol 2 requires VER_3.
    put_u16(&mut bytes, VREF_VERSYM, 0);
    put_u16(&mut bytes, VREF_VERSYM + 2, 2);
    put_u16(&mut bytes, VREF_VERSYM + 4, 3);
    // One DT_VERNEED record with the two requirements.
    put_u16(
        &mut bytes,
        VREF_VERNEED,
        raven_libc_elf::consts::VER_NEED_CURRENT,
    );
    put_u16(&mut bytes, VREF_VERNEED + 2, 2);
    put_u32(&mut bytes, VREF_VERNEED + 4, VREF_FILE_NAME);
    put_u32(&mut bytes, VREF_VERNEED + 8, 16);
    put_u32(&mut bytes, VREF_VERNEED + 12, 0);
    let aux = VREF_VERNEED + 16;
    put_u32(&mut bytes, aux, raven_libc_elf::hash::gnu_hash(b"VER_1"));
    put_u16(&mut bytes, aux + 4, 0);
    put_u16(&mut bytes, aux + 6, 2);
    put_u32(&mut bytes, aux + 8, VREF_VER_1_NAME);
    put_u32(&mut bytes, aux + 12, 16);
    let aux = VREF_VERNEED + 32;
    put_u32(&mut bytes, aux, raven_libc_elf::hash::gnu_hash(b"VER_3"));
    put_u16(&mut bytes, aux + 4, 0);
    put_u16(&mut bytes, aux + 6, 3);
    put_u32(&mut bytes, aux + 8, VREF_VER_3_NAME);
    put_u32(&mut bytes, aux + 12, 0);

    // The dependency defines foo@VER_1 at 0x111 and the default foo@@VER_2 at 0x222.
    for (index, value) in [(1usize, 0x111u64), (2, 0x222)] {
        let at = VDEP_SYMTAB + index * 24;
        put_u32(&mut bytes, at, VDEP_FOO_NAME);
        bytes[at + 4] =
            (raven_libc_elf::consts::STB_GLOBAL << 4) | raven_libc_elf::consts::STT_FUNC;
        put_u16(&mut bytes, at + 6, 1);
        put_u64(&mut bytes, at + 8, value);
        put_u64(&mut bytes, at + 16, 0x10);
    }
    // DT_VERSYM: VER_1 is the hidden non-default, VER_2 is the default.
    put_u16(&mut bytes, VDEP_VERSYM, 0);
    put_u16(
        &mut bytes,
        VDEP_VERSYM + 2,
        2 | raven_libc_elf::consts::VER_NDX_HIDDEN,
    );
    put_u16(&mut bytes, VDEP_VERSYM + 4, 3);
    // Two DT_VERDEF records, each a 20-byte header and an 8-byte Verdaux.
    let def = VDEP_VERDEF;
    put_u16(&mut bytes, def, raven_libc_elf::consts::VER_DEF_CURRENT);
    put_u16(&mut bytes, def + 2, 0);
    put_u16(&mut bytes, def + 4, 2);
    put_u16(&mut bytes, def + 6, 1);
    put_u32(
        &mut bytes,
        def + 8,
        raven_libc_elf::hash::gnu_hash(b"VER_1"),
    );
    put_u32(&mut bytes, def + 12, 20);
    put_u32(&mut bytes, def + 16, 28);
    put_u32(&mut bytes, def + 20, VDEP_VER_1_NAME);
    put_u32(&mut bytes, def + 24, 0);
    let def = VDEP_VERDEF + 28;
    put_u16(&mut bytes, def, raven_libc_elf::consts::VER_DEF_CURRENT);
    put_u16(&mut bytes, def + 2, 0);
    put_u16(&mut bytes, def + 4, 3);
    put_u16(&mut bytes, def + 6, 1);
    put_u32(
        &mut bytes,
        def + 8,
        raven_libc_elf::hash::gnu_hash(b"VER_2"),
    );
    put_u32(&mut bytes, def + 12, 20);
    put_u32(&mut bytes, def + 16, 0);
    put_u32(&mut bytes, def + 20, VDEP_VER_2_NAME);
    put_u32(&mut bytes, def + 24, 0);

    bytes
}

fn reference_object() -> LoadedObject {
    let mut view = object().view;
    view.bias = 0;
    view.symtab = VREF_SYMTAB as u64;
    view.strtab = VREF_STRTAB as u64;
    view.strsz = 29;
    view.dynsymcount = 3;
    view.hash_sysv = Some(raven_libc_elf::SysvHash {
        nbucket: 1,
        nchain: 3,
        addr: VREF_HASH as u64,
    });
    view.hash_gnu = None;
    view.versym = Some(VREF_VERSYM as u64);
    view.verdef = None;
    view.verneed = Some((VREF_VERNEED as u64, 1));
    loaded(b"libuser.so.1", view)
}

fn dependency_object() -> LoadedObject {
    let mut view = object().view;
    view.bias = 0;
    view.symtab = VDEP_SYMTAB as u64;
    view.strtab = VDEP_STRTAB as u64;
    view.strsz = 17;
    view.dynsymcount = 3;
    view.hash_sysv = Some(raven_libc_elf::SysvHash {
        nbucket: 1,
        nchain: 3,
        addr: VDEP_HASH as u64,
    });
    view.hash_gnu = None;
    view.versym = Some(VDEP_VERSYM as u64);
    view.verdef = Some((VDEP_VERDEF as u64, 2));
    view.verneed = None;
    loaded(b"libdep.so.1", view)
}

fn resolver<'a>(
    table: &'a ObjectTable<'a>,
    mem: &'a SliceMem<'a>,
    scope: &'a raven_libc_elf::Scope,
    cache: &'a mut [Option<Option<SymDef>>],
) -> Resolver<'a, SliceMem<'a>> {
    Resolver {
        table,
        mem,
        scope,
        dynamic_weak: true,
        cache,
        lookups: 0,
    }
}

#[test]
fn a_local_symbol_binds_to_its_own_object_without_a_scope_lookup() {
    let bytes = image();
    let mem = SliceMem::new(0, &bytes);
    let mut objects = [const { None }; crate::loadobj::MAX_OBJECTS];
    objects[0] = Some(object());
    let table = ObjectTable { objects: &objects };
    let scope = raven_libc_elf::Scope::new(ObjId(0));
    let mut cache = vec![None; 2];
    let mut resolver = resolver(&table, &mem, &scope, &mut cache);
    let definition = resolver
        .resolve(ObjId(0), 0)
        .expect("local resolution")
        .expect("definition");
    assert_eq!(definition.obj, ObjId(0));
    assert_eq!(definition.value, 0x1000 + 0x1234);
    assert_eq!(definition.st_value, 0x1234);
    assert_eq!(definition.size, 0x10);
    assert_eq!(resolver.lookups, 0, "a local symbol must not be searched");
}

#[test]
fn a_repeated_weak_undefined_is_resolved_once() {
    let bytes = image();
    let mem = SliceMem::new(0, &bytes);
    let mut objects = [const { None }; crate::loadobj::MAX_OBJECTS];
    objects[0] = Some(object());
    let table = ObjectTable { objects: &objects };
    let scope = raven_libc_elf::Scope::new(ObjId(0));
    let mut cache = vec![None; 2];
    let mut resolver = resolver(&table, &mem, &scope, &mut cache);
    assert_eq!(resolver.resolve(ObjId(0), 1).expect("first"), None);
    assert_eq!(resolver.resolve(ObjId(0), 1).expect("second"), None);
    assert_eq!(
        resolver.lookups, 1,
        "the second reference must hit the cache"
    );
}

#[test]
fn a_cache_slice_carries_definitions_into_a_later_relocation_phase() {
    let bytes = image();
    let mem = SliceMem::new(0, &bytes);
    let mut objects = [const { None }; crate::loadobj::MAX_OBJECTS];
    objects[0] = Some(object());
    let table = ObjectTable { objects: &objects };
    let scope = raven_libc_elf::Scope::new(ObjId(0));
    let mut cache = vec![None; 2];
    {
        let mut first = resolver(&table, &mem, &scope, &mut cache);
        assert_eq!(first.resolve(ObjId(0), 1).expect("first phase"), None);
        assert_eq!(first.lookups, 1);
    }
    let mut later = resolver(&table, &mem, &scope, &mut cache);
    assert_eq!(later.resolve(ObjId(0), 1).expect("later phase"), None);
    assert_eq!(
        later.lookups, 0,
        "a later relocation phase must reuse the resolved entry"
    );
}

#[test]
fn relocation_binds_the_required_symbol_version() {
    let bytes = versioned_image();
    let mem = SliceMem::new(0, &bytes);
    let mut objects = [const { None }; crate::loadobj::MAX_OBJECTS];
    objects[0] = Some(reference_object());
    objects[1] = Some(dependency_object());
    let table = ObjectTable { objects: &objects };
    let mut scope = raven_libc_elf::Scope::new(ObjId(0));
    scope.preload.push(ObjId(1));

    let mut cache = vec![None; 3];
    let mut resolver = Resolver {
        table: &table,
        mem: &mem,
        scope: &scope,
        dynamic_weak: true,
        cache: &mut cache,
        lookups: 0,
    };
    let definition = resolver
        .resolve(ObjId(0), 1)
        .expect("the required version resolves")
        .expect("foo@VER_1");
    assert_eq!(definition.obj, ObjId(1));
    assert_eq!(
        definition.st_value, 0x111,
        "a relocation requiring VER_1 must bind foo@VER_1, not the default foo@@VER_2"
    );

    // A requirement absent from the dependency fails instead of falling back to the default.
    assert_eq!(resolver.resolve(ObjId(0), 2), Err(RelocError::Undefined(2)));

    // Admission names the missing version and the dependency it was required from.
    let locate = |name: &[u8]| {
        if name == b"libdep.so.1" {
            Some(ObjId(1))
        } else {
            None
        }
    };
    assert_eq!(
        raven_libc_elf::verify_object_versions(
            &objects[0].as_ref().expect("reference").view,
            &mem,
            &locate,
            &table,
        ),
        Err(raven_libc_elf::VersionError::Unsatisfied {
            version: VREF_VER_3_NAME,
            library: VREF_FILE_NAME,
            required_by: 0,
        })
    );
}
