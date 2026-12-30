// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Sibling-module compile-fail checks for the retired completion issuance API.
//!
//! Each snippet compiles the production `protect_complete.rs` source directly. The removed
//! success-receipt and request-authority types must not be nameable by another module.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn source() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../kernel/src/memory/protect_complete.rs")
        .canonicalize()
        .expect("production protect_complete.rs")
}

fn compile(root: &Path, name: &str, body: &str) -> std::process::Output {
    let source_path = root.join(format!("{name}.rs"));
    let output_path = root.join(format!("{name}.rmeta"));
    let production = source();
    let snippet = format!(
        "#![allow(dead_code)]\nextern crate self as raven_abi;\npub mod errno {{ pub struct Errno; impl Errno {{ pub const EAGAIN: Self = Self; }} }}\n#[path = {:?}]\nmod protect_complete;\n{body}\n",
        production.display().to_string()
    );
    fs::write(&source_path, snippet).expect("write snippet");
    Command::new("rustc")
        .arg("--edition=2024")
        .arg("--crate-type=lib")
        .arg("--emit=metadata")
        .arg("-o")
        .arg(&output_path)
        .arg(&source_path)
        .output()
        .expect("invoke rustc")
}

#[test]
fn completion_receipt_types_and_unconditional_issuance_are_not_nameable() {
    let root =
        std::env::temp_dir().join(format!("raven-kernel-compile-fail-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("create compile-fail directory");

    let positive = compile(
        &root,
        "valid_policy_control",
        "pub fn ok() { let _ = protect_complete::TlbWait::new(0, 1, 2); let _ = protect_complete::unmap_disposition(true); }",
    );
    assert!(
        positive.status.success(),
        "production policy control failed to compile:\n{}",
        String::from_utf8_lossy(&positive.stderr)
    );

    for (name, body) in [
        (
            "literal_success_constructor",
            "pub fn bad() { let _ = protect_complete::TlbCompletion::from_flush; }",
        ),
        (
            "whole_root_success_constructor",
            "pub fn bad() { let _ = protect_complete::TlbCompletion::from_whole_root_retirement; }",
        ),
        (
            "pending_receipt_state",
            "pub fn bad() { let _ = protect_complete::RetirementState::new; }",
        ),
        (
            "caller_supplied_request",
            "pub fn bad() { let _ = protect_complete::RetirementRequest::new; }",
        ),
        (
            "caller_supplied_identity",
            "pub fn bad() { let _ = protect_complete::RootIdentity::new; }",
        ),
        (
            "caller_supplied_scope",
            "pub fn bad() { let _ = protect_complete::RetirementScope::whole_root; }",
        ),
    ] {
        let output = compile(&root, name, body);
        assert!(!output.status.success(), "{name} unexpectedly compiled");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("cannot find") || stderr.contains("no associated"),
            "{name} failed without an unresolved production type/constructor:\n{stderr}"
        );
    }
    let _ = fs::remove_dir_all(&root);
}

fn find_rlib(deps: &Path, prefix: &str) -> PathBuf {
    let mut candidates: Vec<(std::time::SystemTime, PathBuf)> = fs::read_dir(deps)
        .expect("read target deps")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().is_some_and(|ext| ext == "rlib")
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(prefix))
        })
        .filter_map(|path| {
            let modified = fs::metadata(&path).ok()?.modified().ok()?;
            Some((modified, path))
        })
        .collect();
    candidates.sort_by_key(|(modified, _)| *modified);
    candidates
        .pop()
        .map(|(_, path)| path)
        .expect("production dependency rlib")
}

fn compile_kernel_aspace(root: &Path, rlib: &Path, name: &str, body: &str) -> std::process::Output {
    let source_path = root.join(format!("{name}.rs"));
    let output_path = root.join(format!("{name}.rmeta"));
    let aspace = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../kernel/src/memory/aspace.rs")
        .canonicalize()
        .expect("production aspace.rs");
    let snippet = format!(
        r#"#![allow(dead_code, unused_imports)]
extern crate raven_rmm;
mod memory {{
    pub mod frame {{
        #[derive(Clone, Copy, PartialEq, Eq)]
        pub struct PhysAddr(pub u64);
        #[derive(Default)]
        pub struct TableToken;
        pub fn alloc_zeroed_table_frame() -> Option<(PhysAddr, TableToken)> {{ None }}
        pub fn free_unlinked_table_frame(_frame: PhysAddr, _token: TableToken) -> Result<(), ()> {{ Ok(()) }}
        pub fn mark_table_live(_frame: PhysAddr, _token: TableToken) -> bool {{ true }}
    }}
    pub mod root_lifecycle {{
        use core::marker::PhantomData;
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub struct RootIncarnation(u64);
        impl RootIncarnation {{
            pub const fn raw(self) -> u64 {{ self.0 }}
            pub const fn from_raw(raw: u64) -> Self {{ Self(raw) }}
            pub const fn is_none(self) -> bool {{ self.0 == 0 }}
        }}
        pub struct Retirement;
        pub struct RootLease<'a> {{
            root: u64,
            incarnation: RootIncarnation,
            _marker: PhantomData<&'a ()>,
        }}
        impl<'a> RootLease<'a> {{
            pub fn root(&self) -> u64 {{ self.root }}
            pub fn incarnation(&self) -> RootIncarnation {{ self.incarnation }}
        }}
        impl Drop for RootLease<'_> {{ fn drop(&mut self) {{}} }}
        pub struct RootLifecycle;
        impl RootLifecycle {{
            pub fn lease_root(&'static self, root: u64, incarnation: RootIncarnation) -> Option<RootLease<'static>> {{
                Some(RootLease {{ root, incarnation, _marker: PhantomData }})
            }}
            pub fn validate_active_binding(&self, _root: u64, _incarnation: RootIncarnation) -> bool {{ true }}
            pub fn register_root(&self, root: u64) -> Result<RootIncarnation, ()> {{ Ok(RootIncarnation(root)) }}
            pub fn begin_retirement(&self, _root: u64, _incarnation: RootIncarnation) -> Result<Retirement, ()> {{ Ok(Retirement) }}
            pub fn finish_retirement(&self, _retirement: Retirement) {{}}
        }}
        pub static ROOT_LIFECYCLE: RootLifecycle = RootLifecycle;
    }}
    pub mod paging {{
        use core::ptr;
        pub struct KernelFrameAllocator;
        impl raven_rmm::FrameAllocator for KernelFrameAllocator {{
            type Token = crate::memory::frame::TableToken;
            fn allocate(&mut self) -> Option<raven_rmm::PhysAddr> {{ None }}
            fn free(&mut self, _frame: raven_rmm::PhysAddr) {{}}
        }}
        pub struct KernelPhysMemory;
        impl raven_rmm::PhysMemory for KernelPhysMemory {{
            fn phys_to_virt(&self, _phys: raven_rmm::PhysAddr) -> *mut u8 {{ ptr::null_mut() }}
        }}
        pub struct KernelTlb;
        impl raven_rmm::TlbFlusher for KernelTlb {{
            fn flush(&mut self, _virt: raven_rmm::VirtAddr) {{}}
            fn flush_all(&mut self) {{}}
        }}
        pub type KernelMapper<'a> = raven_rmm::Mapper<'a, KernelFrameAllocator, KernelPhysMemory, KernelTlb, raven_rmm::X86_64Encoding>;
        pub type OwnerKernelMapper<'a> = KernelMapper<'a>;
        pub struct KernelMapperBackend;
        impl KernelMapperBackend {{
            pub fn new(_authority: &crate::memory::aspace::OwnerMapperCapability) -> Self {{ Self }}
            pub fn mapper<'a>(
                &'a mut self,
                _root: raven_rmm::PhysAddr,
                _identity: u64,
                _authority: &crate::memory::aspace::OwnerMapperCapability,
            ) -> Result<OwnerKernelMapper<'a>, raven_rmm::MapError> {{
                Err(raven_rmm::MapError::OutOfFrames)
            }}
        }}
        pub fn kernel_root() -> Option<raven_rmm::PhysAddr> {{ None }}
        pub fn with_kernel_mapper<R>(_operation: impl FnOnce(&mut KernelMapper<'_>) -> R) -> Result<R, raven_rmm::MapError> {{
            Err(raven_rmm::MapError::OutOfFrames)
        }}
    }}
    pub mod table_retire {{
        use raven_rmm::DetachedTables;
        use super::root_lifecycle::RootLease;
        use super::aspace::{{RootTeardown, SealedRemoval}};
        pub struct PendingTableRetirement;
        pub struct QuarantinedTables;
        pub fn retire_address_space(_teardown: RootTeardown) {{}}
        pub fn pending_from_sealed(_sealed: SealedRemoval) -> Result<PendingTableRetirement, QuarantinedTables> {{ Ok(PendingTableRetirement) }}
        pub fn abandon_owner(_tables: Option<DetachedTables>, _lease: Option<RootLease<'static>>) -> QuarantinedTables {{ QuarantinedTables }}
    }}
    #[path = {:?}]
    pub mod aspace;
}}
{body}
"#,
        aspace.display().to_string()
    );
    fs::write(&source_path, snippet).expect("write kernel compile snippet");
    let deps = rlib.parent().expect("rlib deps directory");
    Command::new("rustc")
        .arg("--edition=2024")
        .arg("--crate-type=lib")
        .arg("--emit=metadata")
        .arg("-o")
        .arg(&output_path)
        .arg("-L")
        .arg(format!("dependency={}", deps.display()))
        .arg("--extern")
        .arg(format!("raven_rmm={}", rlib.display()))
        .arg(&source_path)
        .output()
        .expect("invoke rustc")
}

#[test]
fn kernel_owner_and_destruction_boundaries_reject_forbidden_operations() {
    let root = std::env::temp_dir().join(format!("raven-kernel-aspace-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("create compile-fail directory");
    let exe = std::env::current_exe().expect("current test executable");
    let deps = exe.parent().expect("test binary directory");
    let rlib = find_rlib(deps, "libraven_rmm-");

    let positive = compile_kernel_aspace(
        &root,
        &rlib,
        "valid_aspace_control",
        "pub fn ok() { let _ = memory::aspace::AddressSpace::new(); }",
    );
    assert!(
        positive.status.success(),
        "production aspace.rs control failed to compile:\n{}",
        String::from_utf8_lossy(&positive.stderr)
    );

    for (name, body, expected) in [
        (
            "wrapper_hides_raw_pruning",
            "pub fn bad(m: &mut memory::aspace::AddressSpaceMapper<'_>, v: raven_rmm::VirtAddr, d: &mut raven_rmm::DetachedTables) { let _ = m.unmap_retiring(v, d); }",
            "no method named `unmap_retiring`",
        ),
        (
            "owner_has_no_collection_accessor",
            "pub fn bad(owner: &mut memory::aspace::RemovalOwner) { let _ = owner.tables_mut(); }",
            "no method named `tables_mut`",
        ),
        (
            "owner_private_collection_field",
            "pub fn bad(owner: &memory::aspace::RemovalOwner) { let _ = &owner.tables; }",
            "private",
        ),
        (
            "owner_private_root_field",
            "pub fn bad(owner: &mut memory::aspace::RemovalOwner) { owner.root = raven_rmm::PhysAddr(4096); }",
            "private",
        ),
        (
            "foreign_lease_cannot_enter_owner_begin",
            "pub fn bad(lease: memory::root_lifecycle::RootLease<'static>) { let _ = memory::aspace::RemovalOwner::begin(lease, 0x400000, 4096); }",
            "expected `&AddressSpace`",
        ),
        (
            "teardown_token_not_forgeable",
            "pub fn bad() { let _ = memory::aspace::RootTeardown { root: raven_rmm::PhysAddr(4096), incarnation: memory::root_lifecycle::RootIncarnation::from_raw(1) }; }",
            "private",
        ),
        (
            "sealed_removal_not_forgeable",
            "pub fn bad(t: raven_rmm::DetachedTables, l: memory::root_lifecycle::RootLease<'static>) { let _ = memory::aspace::SealedRemoval { tables: t, lease: l, root: raven_rmm::PhysAddr(4096), incarnation: memory::root_lifecycle::RootIncarnation::from_raw(1) }; }",
            "private",
        ),
        (
            "owner_mapper_capability_not_forgeable",
            "pub fn bad() { let _ = memory::aspace::OwnerMapperCapability { _private: () }; }",
            "private",
        ),
    ] {
        let output = compile_kernel_aspace(&root, &rlib, name, body);
        assert!(!output.status.success(), "{name} unexpectedly compiled");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(expected),
            "{name} failed without expected {expected:?}:\n{stderr}"
        );
    }
    let _ = fs::remove_dir_all(&root);
}

fn compile_kernel_backend(
    root: &Path,
    rlib: &Path,
    name: &str,
    body: &str,
) -> std::process::Output {
    let source_path = root.join(format!("{name}.rs"));
    let output_path = root.join(format!("{name}.rmeta"));
    let backend = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../kernel/src/memory/paging_backend.rs")
        .canonicalize()
        .expect("production paging_backend.rs");
    let snippet = format!(
        r#"#![allow(dead_code, unused_imports)]
extern crate raven_rmm;
#[macro_export]
macro_rules! kprintln {{
    ($($arg:tt)*) => {{ let _ = format_args!($($arg)*); }};
}}
mod memory {{
    pub mod frame {{
        #[derive(Clone, Copy, PartialEq, Eq)]
        pub struct PhysAddr(pub u64);
        #[derive(Default)]
        pub struct TableToken;
        pub fn alloc_zeroed_frame() -> Option<PhysAddr> {{ None }}
        pub fn alloc_zeroed_table_frame() -> Option<(PhysAddr, TableToken)> {{ None }}
        pub fn free_unlinked_table_frame(_frame: PhysAddr, _token: TableToken) -> Result<(), ((), TableToken)> {{ Ok(()) }}
        pub fn admit_table_frame(_frame: PhysAddr, token: TableToken) -> Result<TableToken, (PhysAddr, TableToken)> {{ Ok(token) }}
        pub fn rollback_admitted_frame(_frame: PhysAddr, token: TableToken) -> Result<TableToken, (PhysAddr, TableToken)> {{ Ok(token) }}
        pub fn publish_admitted_frame(_frame: PhysAddr, _token: TableToken) -> bool {{ true }}
        pub fn mark_table_detached(_frame: PhysAddr) -> Option<TableToken> {{ Some(TableToken) }}
        pub fn mark_table_reattached(_frame: PhysAddr, _token: TableToken) -> bool {{ true }}
        pub fn free_frame(_frame: PhysAddr) -> Result<(), ()> {{ Ok(()) }}
        pub fn phys_to_virt(_frame: PhysAddr) -> *mut u8 {{ core::ptr::null_mut() }}
    }}
}}
#[path = {:?}]
mod paging_backend;
{body}
"#,
        backend.display().to_string()
    );
    fs::write(&source_path, snippet).expect("write backend compile snippet");
    let deps = rlib.parent().expect("rlib deps directory");
    Command::new("rustc")
        .arg("--edition=2024")
        .arg("--crate-type=lib")
        .arg("--emit=metadata")
        .arg("-o")
        .arg(&output_path)
        .arg("-L")
        .arg(format!("dependency={}", deps.display()))
        .arg("--extern")
        .arg(format!("raven_rmm={}", rlib.display()))
        .arg(&source_path)
        .output()
        .expect("invoke rustc")
}

#[test]
fn kernel_backend_cannot_be_constructed_for_retiring_mutation() {
    let root = std::env::temp_dir().join(format!("raven-kernel-backend-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("create backend compile directory");
    let exe = std::env::current_exe().expect("current test executable");
    let deps = exe.parent().expect("test binary directory");
    let rlib = find_rlib(deps, "libraven_rmm-");

    let positive = compile_kernel_backend(
        &root,
        &rlib,
        "valid_backend_metrics",
        "pub fn ok() { let _ = paging_backend::page_table_frames(); }",
    );
    assert!(
        positive.status.success(),
        "production paging_backend control failed to compile:\n{}",
        String::from_utf8_lossy(&positive.stderr)
    );

    for (name, body, expected) in [
        (
            "forged_identity_mapper",
            r#"pub fn bad() {
            let mut alloc = paging_backend::KernelFrameAllocator;
            let memory = paging_backend::KernelPhysMemory;
            let mut tlb = paging_backend::KernelTlb;
            let root = raven_rmm::PhysAddr(4096);
            let _ = raven_rmm::Mapper::with_identity(root, 7, &mut alloc, &memory, &mut tlb).unwrap();
            let _ = raven_rmm::DetachedTables::begin_removal(root, 7, 0x400000, 4096).unwrap();
        }"#,
            "private",
        ),
        (
            "backend_allocator_literal",
            "pub fn bad() { let _ = paging_backend::KernelFrameAllocator { _private: () }; }",
            "private",
        ),
        (
            "backend_memory_literal",
            "pub fn bad() { let _ = paging_backend::KernelPhysMemory { _private: () }; }",
            "private",
        ),
        (
            "backend_tlb_literal",
            "pub fn bad() { let _ = paging_backend::KernelTlb { _private: () }; }",
            "private",
        ),
        (
            "free_unlinked_without_token",
            "pub fn bad(alloc: &mut paging_backend::KernelFrameAllocator) { raven_rmm::FrameAllocator::free_unlinked(alloc, raven_rmm::PhysAddr(4096)); }",
            "arguments",
        ),
        (
            "table_unlinked_without_token",
            "pub fn bad(alloc: &mut paging_backend::KernelFrameAllocator) { let _ = raven_rmm::FrameAllocator::table_unlinked(alloc, raven_rmm::PhysAddr(4096)); }",
            "arguments",
        ),
        (
            "table_reattached_without_token",
            "pub fn bad(alloc: &mut paging_backend::KernelFrameAllocator) { let _ = raven_rmm::FrameAllocator::table_reattached(alloc, raven_rmm::PhysAddr(4096)); }",
            "arguments",
        ),
        (
            "table_linked_without_token",
            "pub fn bad(alloc: &mut paging_backend::KernelFrameAllocator) { let _ = raven_rmm::FrameAllocator::table_linked(alloc, raven_rmm::PhysAddr(4096)); }",
            "arguments",
        ),
        (
            "table_published_without_token",
            "pub fn bad(alloc: &mut paging_backend::KernelFrameAllocator) { let _ = raven_rmm::FrameAllocator::table_published(alloc, raven_rmm::PhysAddr(4096)); }",
            "arguments",
        ),
    ] {
        let output = compile_kernel_backend(&root, &rlib, name, body);
        assert!(
            !output.status.success(),
            "{name} unexpectedly compiled:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(expected),
            "{name} failed without expected {expected:?}:\n{stderr}"
        );
    }
    let _ = fs::remove_dir_all(&root);
}

fn compile_kernel_backend_wrapped(
    root: &Path,
    rlib: &Path,
    name: &str,
    body: &str,
) -> std::process::Output {
    let source_path = root.join(format!("{name}.rs"));
    let output_path = root.join(format!("{name}.rmeta"));
    let backend = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../kernel/src/memory/paging_backend.rs")
        .canonicalize()
        .expect("production paging_backend.rs");
    let snippet = format!(
        r#"#![allow(dead_code, unused_imports)]
extern crate raven_rmm;
#[macro_export]
macro_rules! kprintln {{
    ($($arg:tt)*) => {{ let _ = format_args!($($arg)*); }};
}}
mod memory {{
    pub mod frame {{
        #[derive(Clone, Copy, PartialEq, Eq)]
        pub struct PhysAddr(pub u64);
        #[derive(Default)]
        pub struct TableToken;
        pub fn alloc_zeroed_frame() -> Option<PhysAddr> {{ None }}
        pub fn alloc_zeroed_table_frame() -> Option<(PhysAddr, TableToken)> {{ None }}
        pub fn free_unlinked_table_frame(_frame: PhysAddr, _token: TableToken) -> Result<(), ((), TableToken)> {{ Ok(()) }}
        pub fn admit_table_frame(_frame: PhysAddr, token: TableToken) -> Result<TableToken, (PhysAddr, TableToken)> {{ Ok(token) }}
        pub fn rollback_admitted_frame(_frame: PhysAddr, token: TableToken) -> Result<TableToken, (PhysAddr, TableToken)> {{ Ok(token) }}
        pub fn publish_admitted_frame(_frame: PhysAddr, _token: TableToken) -> bool {{ true }}
        pub fn mark_table_detached(_frame: PhysAddr) -> Option<TableToken> {{ Some(TableToken) }}
        pub fn mark_table_reattached(_frame: PhysAddr, _token: TableToken) -> bool {{ true }}
        pub fn free_frame(_frame: PhysAddr) -> Result<(), ()> {{ Ok(()) }}
        pub fn phys_to_virt(_frame: PhysAddr) -> *mut u8 {{ core::ptr::null_mut() }}
    }}
}}
mod paging {{
    #[path = {:?}]
    mod backend;
    pub use backend::{{page_table_frames, table_release_failures}};
}}
{body}
"#,
        backend.display().to_string()
    );
    fs::write(&source_path, snippet).expect("write wrapped backend snippet");
    let deps = rlib.parent().expect("rlib deps directory");
    Command::new("rustc")
        .arg("--edition=2024")
        .arg("--crate-type=lib")
        .arg("--emit=metadata")
        .arg("-o")
        .arg(&output_path)
        .arg("-L")
        .arg(format!("dependency={}", deps.display()))
        .arg("--extern")
        .arg(format!("raven_rmm={}", rlib.display()))
        .arg(&source_path)
        .output()
        .expect("invoke rustc")
}

#[test]
fn kernel_backend_module_is_private_to_paging() {
    let root =
        std::env::temp_dir().join(format!("raven-kernel-backend-wrap-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("create wrapped backend directory");
    let exe = std::env::current_exe().expect("current test executable");
    let deps = exe.parent().expect("test binary directory");
    let rlib = find_rlib(deps, "libraven_rmm-");

    let positive = compile_kernel_backend_wrapped(
        &root,
        &rlib,
        "valid_wrapped_metrics",
        "pub fn ok() { let _ = paging::page_table_frames(); }",
    );
    assert!(
        positive.status.success(),
        "wrapped production backend control failed to compile:\n{}",
        String::from_utf8_lossy(&positive.stderr)
    );

    for (name, body, expected) in [
        (
            "backend_module_private",
            "pub fn bad() { let _ = paging::backend::page_table_frames(); }",
            "private",
        ),
        (
            "new_components_not_reexported",
            "pub fn bad() { let _ = paging::new_components(); }",
            "cannot find",
        ),
        (
            "backend_allocator_not_reexported",
            "pub fn bad() { let _ = paging::KernelFrameAllocator; }",
            "cannot find",
        ),
    ] {
        let output = compile_kernel_backend_wrapped(&root, &rlib, name, body);
        assert!(
            !output.status.success(),
            "{name} unexpectedly compiled:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(expected),
            "{name} failed without expected {expected:?}:\n{stderr}"
        );
    }
    let _ = fs::remove_dir_all(&root);
}
