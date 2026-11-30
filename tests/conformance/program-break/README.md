<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->
# Process break conformance (K657-1)

Two independent checks cover the kernel-side process break:

* `src/lib.rs` compiles `kernel/src/memory/program_break.rs` on the host and runs its
  `program_break_ut.rs` tests with nextest: page-rounded growth and shrink, the byte-exact
  query, `RLIMIT_DATA`, `ENOMEM` for a zero break, `EINVAL` below the initial break, overflow,
  instance isolation, exec reset and the inert-until-commit atomicity of the plan.
* `kernel-selftest.toml` boots the x86-64 image with `programbreak-selftest=1` and drives the real
  `UserAddressSpace::set_break` adapter (zero-filled writable pages, page-granular shrink, the
  collision path with the break unchanged, bounds/limits, instance isolation and the frame
  balance after teardown), then the actual process paths: `process::new_forked_process` checks
  child inheritance, independent child/parent growth and distinct roots, and
  `process::exec::replace_image_from_user` replaces a real image and checks the break reset to the
  new main-image end.

```sh
cargo nextest run --manifest-path tests/conformance/program-break/Cargo.toml --no-fail-fast
cargo xtask qtest --case tests/conformance/program-break/kernel-selftest.toml
```

## Donor

The state machine follows NetBSD `36eddebcc36cb0775aa2962005b9c05419a6ff01`
`sys/uvm/uvm_unix.c` `sys_obreak` and the `brk(2)` contract: `nbreak = round_page(nsize)`,
`ENOMEM` for a zero break, the `RLIMIT_DATA` bound on the total data segment, a single grow
mapping and a shrink release with the size updated only after the map succeeded. The kernel
enforces the `brk(2)` "not below the initial break" rule itself because this mechanism has no
libc `__minbrk` clamp in front of it. Illumos `usr/src/uts/common/os/grow.c` `brk_internal`
(CDDL, behaviour only) supplies the first-call base establishment for a user-mapped image.
Fork inheritance follows `sys/uvm/uvm_map.c` `uvmspace_fork` (the child's `vm_startcopy` keeps
`vm_daddr`/`vm_dsize`) and exec reset follows `sys/kern/kern_exec.c` (`vm_daddr`/`vm_dsize` are
set from the new image after `uvmspace_exec`).
No donor expression is copied; the Rust is an original implementation of the documented
behaviour with a compatibility test per row.
