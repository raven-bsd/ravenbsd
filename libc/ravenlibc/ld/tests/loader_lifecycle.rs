// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S885 loader lifecycle: callback publication, failed-load rollback, dependency init order and
//! sparse-slot walks.

#[path = "support/fixtures.rs"]
mod fixtures;
#[path = "support/host_mapper.rs"]
mod host_mapper;

use host_mapper::{HostApplier, HostMapper, HostMem};
use raven_libc_elf::{DigestError, MemView, ObjId};
use raven_libc_rtld::loadobj::{LoadError, Loader, MAX_OBJECTS};

/// `HostMapper` maps real files; serialise the tests so ranges cannot collide.
static HOST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn loader() -> Option<(Loader<HostMapper, HostMem, HostApplier>, std::path::PathBuf)> {
    let dir = fixtures::required()?;
    let (mapper, mem, applier) = HostMapper::new();
    let mut loader = Loader::new(mapper, mem, applier);
    loader.trust = true;
    let _ = loader.add_library_path(dir.as_os_str().as_encoded_bytes());
    Some((loader, dir))
}

fn word(loader: &Loader<HostMapper, HostMem, HostApplier>, address: usize) -> u64 {
    let bytes = loader.mem.read(address as u64, 8).expect("word");
    u64::from_le_bytes(bytes.try_into().expect("word"))
}

#[test]
fn a_held_object_survives_a_concurrent_close() {
    let _guard = HOST_LOCK.lock().expect("lock");
    let Some((mut loader, _dir)) = loader() else {
        return;
    };
    let id = loader.dlopen(b"libval.so", 0).expect("open");
    let base = loader.object(id).expect("object").mapped.base as usize;
    // A constructor or PHDR callback holds the object across application code.
    loader.hold_object(id);
    let plan = loader.dlclose_prepare(id).expect("close plan");
    assert!(plan.unload, "the reference count reached zero");
    loader.dlclose_finish(plan);
    assert!(
        loader.object(id).is_some(),
        "a held object must stay live for the callback"
    );
    assert_eq!(loader.dladdr(base), Some(id));
    loader.unhold_object(id);
    assert!(
        loader.object(id).is_none(),
        "the object unloads when the last hold returns"
    );
}

#[test]
fn a_failed_load_leaves_no_file_mapping_or_table_entry() {
    let _guard = HOST_LOCK.lock().expect("lock");
    let Some((mut loader, dir)) = loader() else {
        return;
    };
    let deep = dir.join("libdeep.so");
    let deep_bytes = deep.as_os_str().as_encoded_bytes();
    let before_ranges = loader.platform.ranges();
    let before_closes = loader.platform.closes();

    loader.platform.fail_next_open();
    let error = loader
        .load_object(deep_bytes, b"libdeep.so")
        .expect_err("open");
    assert_eq!(error, LoadError::Io(2));
    assert!(loader.by_name(b"libdeep.so").is_none());

    loader.platform.fail_next_read();
    let error = loader
        .load_object(deep_bytes, b"libdeep.so")
        .expect_err("read");
    assert_eq!(error, LoadError::Io(5));
    assert!(loader.by_name(b"libdeep.so").is_none());
    assert_eq!(loader.platform.closes(), before_closes.saturating_add(1));
    assert_eq!(loader.platform.ranges(), before_ranges);

    let textrel = dir.join("libtextrel.so");
    let textrel_closes = loader.platform.closes();
    let error = loader
        .load_object(textrel.as_os_str().as_encoded_bytes(), b"libtextrel.so")
        .expect_err("textrel");
    assert_eq!(error, LoadError::Digest(DigestError::TextRel));
    assert!(loader.by_name(b"libtextrel.so").is_none());
    assert_eq!(
        loader.platform.closes(),
        textrel_closes.saturating_add(1),
        "the descriptor closes after a post-map rejection"
    );
    assert_eq!(
        loader.platform.ranges(),
        before_ranges,
        "a post-map rejection releases the completed mapping"
    );

    // A retry after the failure starts from the same state as the first attempt.
    let val = dir.join("libval.so");
    loader
        .load_object(val.as_os_str().as_encoded_bytes(), b"libval.so")
        .expect("retry");
}

#[test]
fn a_full_table_releases_the_mapped_object() {
    let _guard = HOST_LOCK.lock().expect("lock");
    let Some((mut loader, dir)) = loader() else {
        return;
    };
    let temp = std::env::temp_dir().join(format!("s885-fill-{}", std::process::id()));
    std::fs::create_dir_all(&temp).expect("temp dir");
    let source = dir.join("libdeep.so");
    for index in 0..=MAX_OBJECTS {
        std::fs::copy(&source, temp.join(format!("libfill{index}.so"))).expect("copy");
    }
    for index in 0..MAX_OBJECTS {
        let path = temp.join(format!("libfill{index}.so"));
        loader
            .load_object(
                path.as_os_str().as_encoded_bytes(),
                format!("libfill{index}.so").as_bytes(),
            )
            .expect("fill");
    }
    let before_ranges = loader.platform.ranges();
    let before_closes = loader.platform.closes();
    let overflow = temp.join(format!("libfill{MAX_OBJECTS}.so"));
    let overflow_name = format!("libfill{MAX_OBJECTS}.so");
    let error = loader
        .load_object(
            overflow.as_os_str().as_encoded_bytes(),
            overflow_name.as_bytes(),
        )
        .expect_err("table full");
    assert_eq!(error, LoadError::TooManyObjects);
    assert!(loader.by_name(overflow_name.as_bytes()).is_none());
    assert_eq!(loader.platform.closes(), before_closes.saturating_add(1));
    assert_eq!(
        loader.platform.ranges(),
        before_ranges,
        "a full table must not leak the mapped object"
    );
    let _ = std::fs::remove_dir_all(&temp);
}

#[test]
fn dlopen_orders_new_dependency_initialisers_dependency_first() {
    let _guard = HOST_LOCK.lock().expect("lock");
    let Some((mut loader, _dir)) = loader() else {
        return;
    };
    let outcome = loader
        .dlopen_new(b"libctor_root.so", 0)
        .expect("root object");
    let plan: Vec<ObjId> = outcome.init.into_iter().flatten().collect();
    let dep = loader.by_name(b"libctor_dep.so").expect("dep loaded");
    assert_eq!(plan, vec![dep, outcome.id], "dependency first");
    for id in plan {
        assert!(loader.run_init(id));
    }
    let dep_count = loader
        .dlsym(Some(dep), b"dep_init_count", 0)
        .expect("dep counter");
    let root_count = loader
        .dlsym(Some(outcome.id), b"root_init_count", 0)
        .expect("root counter");
    let saw_dep = loader
        .dlsym(Some(outcome.id), b"root_saw_dep", 0)
        .expect("order word");
    assert_eq!(word(&loader, dep_count), 1, "dependency initialised once");
    assert_eq!(word(&loader, root_count), 1, "dependent initialised once");
    assert_eq!(word(&loader, saw_dep), 1, "the dependency ran first");

    // A second open of the same object runs no initialiser.
    let again = loader
        .dlopen_new(b"libctor_root.so", 0)
        .expect("second open");
    assert!(again.init.into_iter().all(|id| id.is_none()));
    assert_eq!(word(&loader, dep_count), 1);
    assert_eq!(word(&loader, root_count), 1);
}

#[test]
fn a_preloaded_dependency_is_not_initialised_again() {
    let _guard = HOST_LOCK.lock().expect("lock");
    let Some((mut loader, dir)) = loader() else {
        return;
    };
    let dep_path = dir.join("libctor_dep.so");
    let dep = loader
        .load_object(dep_path.as_os_str().as_encoded_bytes(), b"libctor_dep.so")
        .expect("preload dep");
    loader.relocate_all().expect("relocate preload");
    assert!(loader.run_init(dep));
    let dep_count = loader
        .dlsym(Some(dep), b"dep_init_count", 0)
        .expect("dep counter");
    assert_eq!(word(&loader, dep_count), 1);

    let outcome = loader
        .dlopen_new(b"libctor_root.so", 0)
        .expect("root object");
    let plan: Vec<ObjId> = outcome.init.into_iter().flatten().collect();
    assert_eq!(plan, vec![outcome.id], "only the new object initialises");
    assert_eq!(word(&loader, dep_count), 1, "preloaded dep is not re-run");
}

#[test]
fn a_live_object_is_found_after_a_lower_index_unload() {
    let _guard = HOST_LOCK.lock().expect("lock");
    let Some((mut loader, dir)) = loader() else {
        return;
    };
    let low_path = dir.join("libval.so");
    let low = loader
        .load_object(low_path.as_os_str().as_encoded_bytes(), b"libval.so")
        .expect("low");
    let high_path = dir.join("libdeep.so");
    let high = loader
        .load_object(high_path.as_os_str().as_encoded_bytes(), b"libdeep.so")
        .expect("high");
    assert!(low.0 < high.0);
    let base = loader.object(high).expect("high object").mapped.base as usize;
    assert!(loader.unload_object(low));
    assert_eq!(loader.dladdr(base), Some(high), "dladdr sees the live slot");
    let ids: Vec<ObjId> = loader.iterate_ids().into_iter().flatten().collect();
    assert!(ids.contains(&high), "dl_iterate_phdr sees the live slot");
    loader.relocate_all().expect("relocate the live object");
    assert_eq!(loader.dladdr(base), Some(high));
    let _ = dir;
}
