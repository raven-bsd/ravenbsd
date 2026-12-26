<!--
SPDX-License-Identifier: BSD-3-Clause
Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
-->

# raven-libc-rtld

`/usr/libexec/ld-elf.so.1`, the RavenBSD dynamic loader.

The crate is `no_std` on the target, allocation-free in its own objects (the C52 views use the
loader's pool), and host-testable behind the `mapper::Platform` seam. The mapping, loading,
relocation, TLS and `dl*` logic lives in safe Rust; `src/raw/` is the only `unsafe` module
(DR-39 class M) and contains the syscalls, the entry assembly and the C exports. The
`selfreloc` stage is C61's `crt/src/selfreloc.rs`, included by `#[path]`, never copied.

Exports (17): `dlopen`, `dlclose`, `dlsym`, `dlvsym`, `dlerror`, `dladdr`, `dlinfo`,
`dl_iterate_phdr`, `__tls_get_addr`, `_rtld_error_str`, `_rtld_allocate_tls`, `_rtld_free_tls`,
`_rtld_get_stack_prot`, `_rtld_set_dlerror_slot`, `r_debug_state`, `_r_debug_postinit`,
`_rtld_version`. The `RtldTable` in `src/table.rs` is the C64 contract; the loader installs it
through `__rl_dl_install` when the shell provides it.

Build the shared objects:

```sh
cargo xtask libc-pack --arch x86_64 --check
cargo xtask libc-link --arch x86_64 --check
```

Host tests load real x86_64 shared objects through `HostMapper`; the real `libc.so.1` test is
`cargo test -p raven-libc-rtld --test host_libc` and is skipped when the file is absent. The
`host_load` fixture helper honours `RL_RTLD_REQUIRED=1` and turns a missing clang/rust-lld into
a failure.

Target file loads use private `ELF_WINDOW` overlays inside a retained reservation.
See the [mapping ABI and provider contracts](../../../docs/proc-exec.md#shared-libraries-map-with-elf_window)
for protection ceilings, bootstrap trust, boundary copies and `LD_DEBUG=files` counters.
`cargo test --locked -p raven-libc-rtld --lib` exercises the target mapper with
recorded syscalls as well as the generic loader.
