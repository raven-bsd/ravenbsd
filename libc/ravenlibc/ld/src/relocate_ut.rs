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

fn object() -> LoadedObject {
    let mut names = [Name::empty(); MAX_NAMES];
    names[0] = Name::new(b"libcache.so").expect("name");
    LoadedObject {
        view: ObjView {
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

fn resolver<'a>(
    table: &'a ObjectTable<'a>,
    mem: &'a SliceMem<'a>,
    scope: &'a raven_libc_elf::Scope,
) -> Resolver<'a, SliceMem<'a>> {
    Resolver {
        table,
        mem,
        scope,
        dynamic_weak: true,
        cache: vec![None; 2],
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
    let mut resolver = resolver(&table, &mem, &scope);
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
    let mut resolver = resolver(&table, &mem, &scope);
    assert_eq!(resolver.resolve(ObjId(0), 1).expect("first"), None);
    assert_eq!(resolver.resolve(ObjId(0), 1).expect("second"), None);
    assert_eq!(
        resolver.lookups, 1,
        "the second reference must hit the cache"
    );
}
