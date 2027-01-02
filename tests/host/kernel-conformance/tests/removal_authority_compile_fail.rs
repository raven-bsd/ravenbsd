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
        #[derive(Clone, Copy, Default)]
        pub struct RetirementTraceContext;
        impl RetirementTraceContext {{
            pub const fn new(_root: u64, _incarnation: u64, _operation: u64) -> Self {{ Self }}
        }}
        pub struct RetirementTraceScope;
        pub fn enter_retirement_trace_context(_context: RetirementTraceContext) -> RetirementTraceScope {{ RetirementTraceScope }}
        #[derive(Default)]
        pub struct TableToken;
        #[derive(Clone, Copy, PartialEq, Eq)]
        pub enum FreeError {{
            OutOfRange,
            DoubleFree,
            TableOwned,
            FaultInjection,
            ReleasedUnnormalized,
        }}
        pub fn alloc_zeroed_table_frame() -> Option<(PhysAddr, TableToken)> {{ None }}
        pub fn free_unlinked_table_frame(
            _frame: PhysAddr,
            _token: TableToken,
        ) -> Result<(), (FreeError, TableToken)> {{ Ok(()) }}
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
        pub struct Retirement<'a>(core::marker::PhantomData<&'a ()>);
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
            pub fn begin_retirement(&self, _root: u64, _incarnation: RootIncarnation) -> Result<Retirement<'static>, ()> {{ Ok(Retirement(core::marker::PhantomData)) }}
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
        pub fn next_retirement_operation() -> Option<u64> {{ Some(1) }}
        pub fn retire_address_space(_teardown: RootTeardown) {{}}
        pub fn retire_address_space_pending(
            _teardown: RootTeardown,
            _retirement: crate::memory::root_lifecycle::Retirement<'static>,
        ) {{}}
        pub fn pending_from_sealed(_sealed: SealedRemoval) -> Result<PendingTableRetirement, QuarantinedTables> {{ Ok(PendingTableRetirement) }}
        pub fn abandon_owner(_tables: Option<DetachedTables>, _lease: Option<RootLease<'static>>) -> QuarantinedTables {{ QuarantinedTables }}
        pub fn quarantine_exceptional_table(_frame: raven_rmm::PhysAddr) -> bool {{ false }}
        pub fn quarantine_failed_unlinked(
            _frame: raven_rmm::PhysAddr,
            _error: crate::memory::frame::FreeError,
        ) -> bool {{ false }}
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
        #[derive(Clone, Copy, PartialEq, Eq)]
        pub enum FreeError {{
            OutOfRange,
            DoubleFree,
            TableOwned,
            FaultInjection,
            ReleasedUnnormalized,
        }}
        pub fn alloc_zeroed_frame() -> Option<PhysAddr> {{ None }}
        pub fn alloc_zeroed_table_frame() -> Option<(PhysAddr, TableToken)> {{ None }}
        pub fn free_unlinked_table_frame(
            _frame: PhysAddr,
            _token: TableToken,
        ) -> Result<(), (FreeError, TableToken)> {{ Ok(()) }}
        pub fn admit_table_frame(_frame: PhysAddr, token: TableToken) -> Result<TableToken, (PhysAddr, TableToken)> {{ Ok(token) }}
        pub fn rollback_admitted_frame(_frame: PhysAddr, token: TableToken) -> Result<TableToken, (PhysAddr, TableToken)> {{ Ok(token) }}
        pub fn publish_admitted_frame(_frame: PhysAddr, _token: TableToken) -> bool {{ true }}
        pub fn mark_table_detached<T>(_authority: &T, _frame: PhysAddr) -> Option<TableToken> {{ Some(TableToken) }}
        pub fn mark_table_detached_for_removal<T>(_authority: &T, _frame: PhysAddr) -> Option<TableToken> {{ Some(TableToken) }}
        pub fn mark_table_reattached(_frame: PhysAddr, _token: TableToken) -> bool {{ true }}
        pub fn free_frame(_frame: PhysAddr) -> Result<(), ()> {{ Ok(()) }}
        pub fn quarantine_table_frame(_frame: PhysAddr) -> bool {{ false }}
        pub fn phys_to_virt(_frame: PhysAddr) -> *mut u8 {{ core::ptr::null_mut() }}
    }}
    pub mod table_retire {{
        pub fn quarantine_exceptional_table(_frame: raven_rmm::PhysAddr) -> bool {{ false }}
        pub fn quarantine_failed_unlinked(
            _frame: raven_rmm::PhysAddr,
            _error: crate::memory::frame::FreeError,
        ) -> bool {{ false }}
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
        #[derive(Clone, Copy, PartialEq, Eq)]
        pub enum FreeError {{
            OutOfRange,
            DoubleFree,
            TableOwned,
            FaultInjection,
            ReleasedUnnormalized,
        }}
        pub fn alloc_zeroed_frame() -> Option<PhysAddr> {{ None }}
        pub fn alloc_zeroed_table_frame() -> Option<(PhysAddr, TableToken)> {{ None }}
        pub fn free_unlinked_table_frame(
            _frame: PhysAddr,
            _token: TableToken,
        ) -> Result<(), (FreeError, TableToken)> {{ Ok(()) }}
        pub fn admit_table_frame(_frame: PhysAddr, token: TableToken) -> Result<TableToken, (PhysAddr, TableToken)> {{ Ok(token) }}
        pub fn rollback_admitted_frame(_frame: PhysAddr, token: TableToken) -> Result<TableToken, (PhysAddr, TableToken)> {{ Ok(token) }}
        pub fn publish_admitted_frame(_frame: PhysAddr, _token: TableToken) -> bool {{ true }}
        pub fn mark_table_detached<T>(_authority: &T, _frame: PhysAddr) -> Option<TableToken> {{ Some(TableToken) }}
        pub fn mark_table_detached_for_removal<T>(_authority: &T, _frame: PhysAddr) -> Option<TableToken> {{ Some(TableToken) }}
        pub fn mark_table_reattached(_frame: PhysAddr, _token: TableToken) -> bool {{ true }}
        pub fn free_frame(_frame: PhysAddr) -> Result<(), ()> {{ Ok(()) }}
        pub fn quarantine_table_frame(_frame: PhysAddr) -> bool {{ false }}
        pub fn phys_to_virt(_frame: PhysAddr) -> *mut u8 {{ core::ptr::null_mut() }}
    }}
    pub mod table_retire {{
        pub fn quarantine_exceptional_table(_frame: raven_rmm::PhysAddr) -> bool {{ false }}
        pub fn quarantine_failed_unlinked(
            _frame: raven_rmm::PhysAddr,
            _error: crate::memory::frame::FreeError,
        ) -> bool {{ false }}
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
            "new_owner_components_not_reexported",
            "pub fn bad() { let _ = paging::new_owner_components(); }",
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

fn compile_kernel_paging(root: &Path, rlib: &Path, name: &str, body: &str) -> std::process::Output {
    let source_path = root.join(format!("{name}.rs"));
    let output_path = root.join(format!("{name}.rmeta"));
    let paging = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../kernel/src/memory/paging.rs")
        .canonicalize()
        .expect("production paging.rs");
    let snippet = format!(
        r#"#![allow(dead_code, unused_imports, unused_variables, clippy::all)]
extern crate alloc;
extern crate raven_rmm;
extern crate self as raven_abi;
extern crate self as raven_bootinfo;

#[macro_export]
macro_rules! kprintln {{
    ($($arg:tt)*) => {{ let _ = format_args!($($arg)*); }};
}}

pub mod layout {{
    pub mod x86_64 {{
        pub const HHDM_BASE: u64 = 0xffff_8000_0000_0000;
        pub const KERNEL_HEAP_BASE: u64 = 0xffff_c000_0000_0000;
    }}
    pub mod aarch64 {{
        pub const HHDM_BASE: u64 = 0xffff_0000_0000_0000;
        pub const KERNEL_HEAP_BASE: u64 = 0xffff_c000_0000_0000;
    }}
}}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MemoryKind {{
    Usable,
    LoaderReclaimable,
    AcpiReclaimable,
    KernelAndModules,
    AcpiNvs,
    Reserved,
    Mmio,
    BadMemory,
}}

#[derive(Clone, Copy)]
pub struct MemoryRegion {{
    pub base: u64,
    pub len: u64,
    pub kind: u32,
    pub reserved: u32,
}}

impl MemoryRegion {{
    pub const fn end(&self) -> Option<u64> {{ self.base.checked_add(self.len) }}
    pub fn kind(&self) -> Option<MemoryKind> {{
        Some(match self.kind {{
            0 => MemoryKind::Usable,
            1 => MemoryKind::LoaderReclaimable,
            2 => MemoryKind::KernelAndModules,
            3 => MemoryKind::AcpiReclaimable,
            4 => MemoryKind::AcpiNvs,
            5 => MemoryKind::Reserved,
            6 => MemoryKind::Mmio,
            7 => MemoryKind::BadMemory,
            _ => return None,
        }})
    }}
}}

#[derive(Clone, Copy)]
pub struct PhysRange {{
    pub base: u64,
    pub len: u64,
}}

impl PhysRange {{
    pub const fn end(&self) -> Option<u64> {{ self.base.checked_add(self.len) }}
}}

#[derive(Clone, Copy)]
pub struct BootInfo {{
    pub hhdm_offset: u64,
    pub kernel_virt_base: u64,
    pub kernel_phys_base: u64,
    pub cmdline: PhysRange,
    pub memory_map_base: u64,
    pub memory_map_len: u64,
    pub acpi_rsdp: u64,
}}

impl BootInfo {{
    pub const fn zeroed() -> Self {{
        Self {{
            hhdm_offset: 0,
            kernel_virt_base: 0,
            kernel_phys_base: 0,
            cmdline: PhysRange {{ base: 0, len: 0 }},
            memory_map_base: 0,
            memory_map_len: 0,
            acpi_rsdp: 0,
        }}
    }}
}}

pub mod boot {{
    use super::{{BootInfo, MemoryRegion}};
    pub struct BootData {{
        pub info: BootInfo,
        pub cmdline: &'static [u8],
        pub memory_map: &'static [MemoryRegion],
    }}
    pub fn exit_qemu(_code: u64) -> ! {{ loop {{}} }}
}}

pub mod cmdline {{
    pub struct CmdLine;
    impl CmdLine {{
        pub fn parse(_cmdline: &[u8]) -> Self {{ Self }}
        pub fn get(&self, _key: &str) -> Option<&str> {{ None }}
    }}
}}

pub mod module {{
    use raven_bootinfo::PhysRange;
    pub fn reserve_mapping_fixture(
        _cmdline: &[u8],
    ) -> Result<Option<PhysRange>, crate::memory::paging::PagingError> {{
        Ok(None)
    }}
    pub fn mapping_selftest(
        _reserved: PhysRange,
    ) -> Result<(), crate::memory::paging::PagingError> {{
        Ok(())
    }}
}}

pub mod arch {{
    pub fn halt() -> ! {{ loop {{}} }}
    pub mod acpi {{
        pub fn capture_early(_rsdp: u64) {{}}
    }}
}}

pub mod memory {{
    pub mod aspace {{
        pub struct OwnerMapperCapability {{ _private: () }}
    }}
    pub mod root_lifecycle {{
        #[derive(Clone, Copy)]
        pub struct RootIncarnation(u64);
        impl RootIncarnation {{
            pub const fn raw(self) -> u64 {{ self.0 }}
            pub const fn from_raw(raw: u64) -> Self {{ Self(raw) }}
        }}
        pub struct Activation;
        pub struct RootLifecycle;
        impl RootLifecycle {{
            pub fn register_root(&'static self, root: u64) -> Result<RootIncarnation, ()> {{
                Ok(RootIncarnation(root))
            }}
            pub fn begin_activation(
                &'static self,
                _cpu: usize,
                _root: u64,
                _incarnation: RootIncarnation,
            ) -> Result<Activation, ()> {{
                Ok(Activation)
            }}
            pub fn complete_activation(&self, _activation: Activation) {{}}
        }}
        pub static ROOT_LIFECYCLE: RootLifecycle = RootLifecycle;
    }}
    pub mod table_reader {{
        use raven_rmm::PhysAddr;
        pub fn before_table_read(_phys: PhysAddr) {{}}
    }}
    pub mod table_retire {{
        use core::marker::PhantomData;
        pub struct RootRetirementContext<'a> {{
            _private: PhantomData<&'a ()>,
        }}
        impl<'a> RootRetirementContext<'a> {{
            pub fn root(&self) -> raven_rmm::PhysAddr {{ raven_rmm::PhysAddr(0) }}
            pub fn root_entries(&self) -> usize {{ 256 }}
            pub fn accept_detached(
                &mut self,
                _child: raven_rmm::PhysAddr,
            ) -> crate::memory::paging::DetachStep {{
                crate::memory::paging::DetachStep::Continue
            }}
            pub fn reserve_detached_identity(&mut self) -> bool {{ true }}
        }}
        pub fn quarantine_exceptional_table(_frame: raven_rmm::PhysAddr) -> bool {{ false }}
        pub fn quarantine_failed_unlinked(
            _frame: raven_rmm::PhysAddr,
            _error: crate::memory::frame::FreeError,
        ) -> bool {{ false }}
        pub fn quarantine_rejected_frames(
            _batch: crate::memory::frame::RejectedFrameBatch,
        ) {{}}
        pub fn quarantine_retained_rollback(
            _frames: &[crate::memory::frame::PhysAddr],
        ) {{}}
        pub fn allocation_free_rejections() {{}}
    }}
    pub mod frame {{
        #[derive(Clone, Copy, PartialEq, Eq)]
        pub struct PhysAddr(pub u64);
        #[derive(Default)]
        pub struct TableToken;
        #[derive(Clone, Copy, PartialEq, Eq)]
        pub enum FreeError {{
            OutOfRange,
            DoubleFree,
            TableOwned,
            FaultInjection,
            ReleasedUnnormalized,
        }}
        pub struct RejectedFrameBatch;
        impl RejectedFrameBatch {{
            pub fn is_empty(&self) -> bool {{ true }}
            pub fn retained_len(&self) -> usize {{ 0 }}
        }}
        pub struct FreeBatchResult {{
            pub freed: usize,
            pub rejected: RejectedFrameBatch,
        }}
        pub const PAGE_SIZE: u64 = 4096;
        pub const FREE_BATCH_CAPACITY: usize = 64;
        pub fn free_batch(_frames: &[PhysAddr]) -> FreeBatchResult {{
            FreeBatchResult {{ freed: 0, rejected: RejectedFrameBatch }}
        }}
        pub fn alloc_zeroed_table_frame() -> Option<(PhysAddr, TableToken)> {{ None }}
        pub fn free_unlinked_table_frame(
            _frame: PhysAddr,
            _token: TableToken,
        ) -> Result<(), (FreeError, TableToken)> {{
            Ok(())
        }}
        pub fn mark_table_live(_frame: PhysAddr, _token: TableToken) -> bool {{ true }}
        pub fn admit_table_frame(
            _frame: PhysAddr,
            token: TableToken,
        ) -> Result<TableToken, (PhysAddr, TableToken)> {{
            Ok(token)
        }}
        pub fn rollback_admitted_frame(
            _frame: PhysAddr,
            token: TableToken,
        ) -> Result<TableToken, (PhysAddr, TableToken)> {{
            Ok(token)
        }}
        pub fn publish_admitted_frame(_frame: PhysAddr, _token: TableToken) -> bool {{ true }}
        pub fn mark_table_detached<T>(_authority: &T, _frame: PhysAddr) -> Option<TableToken> {{ Some(TableToken) }}
        pub fn mark_table_detached_for_removal<T>(_authority: &T, _frame: PhysAddr) -> Option<TableToken> {{ Some(TableToken) }}
        pub fn mark_table_reattached(_frame: PhysAddr, _token: TableToken) -> bool {{ true }}
        pub fn quarantine_table_frame(_frame: PhysAddr) -> bool {{ false }}
        pub fn alloc_zeroed_frame() -> Option<PhysAddr> {{ None }}
        pub fn free_frame(_frame: PhysAddr) -> Result<(), ()> {{ Ok(()) }}
        pub fn free_range(_base: u64, _len: u64) -> u64 {{ 0 }}
        pub fn reclaim_reserved_range(_base: u64, _len: u64) -> u64 {{ 0 }}
        pub fn alloc_zeroed_batch(_frames: &mut [PhysAddr]) -> usize {{ 0 }}
        pub fn phys_to_virt(_frame: PhysAddr) -> *mut u8 {{ core::ptr::null_mut() }}
        pub fn set_percpu_enabled(_enabled: bool) {{}}
        pub fn selftest() -> bool {{ true }}
    }}
    #[path = {:?}]
    pub mod paging;
}}
{body}
"#,
        paging.display().to_string()
    );
    fs::write(&source_path, snippet).expect("write paging compile snippet");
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
fn paging_exports_require_validated_retirement_owners() {
    let root = std::env::temp_dir().join(format!("raven-kernel-paging-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("create paging compile directory");
    let exe = std::env::current_exe().expect("current test executable");
    let deps = exe.parent().expect("test binary directory");
    let rlib = find_rlib(deps, "libraven_rmm-");

    let positive = compile_kernel_paging(
        &root,
        &rlib,
        "valid_paging_metrics",
        "pub fn ok() { let _ = memory::paging::kernel_root(); }",
    );
    assert!(
        positive.status.success(),
        "production paging.rs control failed to compile:\n{}",
        String::from_utf8_lossy(&positive.stderr)
    );

    for (name, body, expected) in [
        (
            "bare_pa_tree_count",
            "pub fn bad(root: raven_rmm::PhysAddr) { let _ = memory::paging::count_user_table_tree::<raven_rmm::X86_64Encoding>(root); }",
            "arguments",
        ),
        (
            "callback_subtree_detachment",
            "pub fn bad(root: raven_rmm::PhysAddr) { let mut detached = Vec::new(); let _ = memory::paging::detach_user_subtree::<raven_rmm::X86_64Encoding>(root, 3, 256, &mut detached, &mut |_, _| memory::paging::DetachStep::Continue); }",
            "arguments",
        ),
    ] {
        let output = compile_kernel_paging(&root, &rlib, name, body);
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

fn compile_kernel_frame(root: &Path, rlib: &Path, name: &str, body: &str) -> std::process::Output {
    let source_path = root.join(format!("{name}.rs"));
    let output_path = root.join(format!("{name}.rmeta"));
    let frame = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../kernel/src/memory/frame.rs")
        .canonicalize()
        .expect("production frame.rs");
    let snippet = format!(
        r#"#![allow(dead_code, unused_imports, unused_variables, clippy::all)]
extern crate alloc;
extern crate raven_rmm;
extern crate self as raven_bootinfo;
extern crate self as raven_pager;

#[macro_export]
macro_rules! kprintln {{
    ($($arg:tt)*) => {{ let _ = format_args!($($arg)*); }};
}}

pub mod sync {{
    use core::cell::UnsafeCell;
    use core::ops::{{Deref, DerefMut}};
    pub struct IrqSpinLock<T> {{ data: UnsafeCell<T> }}
    unsafe impl<T: Send> Sync for IrqSpinLock<T> {{}}
    impl<T> IrqSpinLock<T> {{
        pub const fn new(value: T) -> Self {{ Self {{ data: UnsafeCell::new(value) }} }}
        pub fn lock(&self) -> IrqGuard<'_, T> {{ IrqGuard {{ lock: self }} }}
        pub fn try_lock(&self) -> Option<IrqGuard<'_, T>> {{ Some(IrqGuard {{ lock: self }}) }}
    }}
    pub struct IrqGuard<'a, T> {{ lock: &'a IrqSpinLock<T> }}
    impl<T> Deref for IrqGuard<'_, T> {{
        type Target = T;
        fn deref(&self) -> &T {{ unsafe {{ &*self.lock.data.get() }} }}
    }}
    impl<T> DerefMut for IrqGuard<'_, T> {{
        fn deref_mut(&mut self) -> &mut T {{ unsafe {{ &mut *self.lock.data.get() }} }}
    }}
}}

pub mod sched {{
    pub mod smp {{
        pub const MAX_CPUS: usize = 64;
        pub fn online_cpus() -> usize {{ 1 }}
        pub mod percpu {{
            pub fn this_cpu() -> usize {{ 0 }}
        }}
    }}
}}

pub mod time {{
    pub fn now_ns() -> u64 {{ 0 }}
}}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MemoryKind {{
    Usable,
    LoaderReclaimable,
    KernelAndModules,
    AcpiReclaimable,
    AcpiNvs,
    Reserved,
    Mmio,
    BadMemory,
}}

#[derive(Clone, Copy)]
pub struct MemoryRegion {{
    pub base: u64,
    pub len: u64,
    pub kind: u32,
    pub reserved: u32,
}}

impl MemoryRegion {{
    pub const fn end(&self) -> Option<u64> {{ self.base.checked_add(self.len) }}
    pub fn kind(&self) -> Option<MemoryKind> {{
        Some(match self.kind {{
            0 => MemoryKind::Usable,
            1 => MemoryKind::LoaderReclaimable,
            2 => MemoryKind::KernelAndModules,
            3 => MemoryKind::AcpiReclaimable,
            4 => MemoryKind::AcpiNvs,
            5 => MemoryKind::Reserved,
            6 => MemoryKind::Mmio,
            7 => MemoryKind::BadMemory,
            _ => return None,
        }})
    }}
}}

pub mod residency {{
    pub fn watermarks(_usable: u64, _cpus: usize) -> (u64, u64) {{ (0, 0) }}
}}

pub mod managed {{
    pub const MAX_FILL_PAGES: u8 = 8;
}}

pub mod memory {{
    pub mod table_retire {{
        use core::marker::PhantomData;
        pub struct TableReleaseAuthority;
        impl TableReleaseAuthority {{
            pub fn trace_context(&self) -> crate::memory::frame::RetirementTraceContext {{ Default::default() }}
        }}
        pub struct RetirementDetachAuthority<'a> {{
            _private: PhantomData<&'a ()>,
        }}
        impl<'a> RetirementDetachAuthority<'a> {{
            pub fn trace_context(&self) -> crate::memory::frame::RetirementTraceContext {{ Default::default() }}
        }}
    }}
    pub mod paging {{
        pub struct RemovalDetachAuthority {{
            _private: (),
        }}
    }}
    #[path = {:?}]
    pub mod frame;
}}
{body}
"#,
        frame.display().to_string()
    );
    fs::write(&source_path, snippet).expect("write frame compile snippet");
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
fn frame_exports_require_detachment_authority() {
    let root = std::env::temp_dir().join(format!("raven-kernel-frame-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("create frame compile directory");
    let exe = std::env::current_exe().expect("current test executable");
    let deps = exe.parent().expect("test binary directory");
    let rlib = find_rlib(deps, "libraven_rmm-");

    let positive = compile_kernel_frame(
        &root,
        &rlib,
        "valid_frame_metrics",
        "pub fn ok() { let _ = memory::frame::is_table_frame(memory::frame::PhysAddr(4096)); }",
    );
    assert!(
        positive.status.success(),
        "production frame.rs control failed to compile:\n{}",
        String::from_utf8_lossy(&positive.stderr)
    );

    for (name, body, expected) in [
        (
            "bare_pa_detach_issuance",
            "pub fn bad(p: memory::frame::PhysAddr) { let _ = memory::frame::mark_table_detached(p); }",
            "arguments",
        ),
        (
            "bare_pa_removal_detach_issuance",
            "pub fn bad(p: memory::frame::PhysAddr) { let _ = memory::frame::mark_table_detached_for_removal(p); }",
            "arguments",
        ),
        (
            "retirement_authority_private",
            "pub fn bad() { let _ = memory::table_retire::RetirementDetachAuthority { _private: core::marker::PhantomData }; }",
            "private",
        ),
        (
            "removal_authority_private",
            "pub fn bad() { let _ = memory::paging::RemovalDetachAuthority { _private: () }; }",
            "private",
        ),
    ] {
        let output = compile_kernel_frame(&root, &rlib, name, body);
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
