# R07 loader fix integration and release retest

SPDX-License-Identifier: BSD-3-Clause
Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

Upstream `reviewer/R06` commit `5ef2de0089e2f01e8d7f886d97a2b2afc730edb1` was fetched
from GitHub and cherry-picked cleanly as `f46320774` onto `reviewer/dtrace-0.1.0`.
No additional loader, VM, relocation or SSH changes were made.

## Passed

* Full integrated `make check`: all jobs passed; 14,284 tests passed, three skipped.
* `cargo nextest run -p raven-libc-rtld`: 170 passed, zero skipped.
* `cargo xtask qtest --case loader-map --arch x86_64`: passed.
* The clean `0.1.0-ufs` image rebuilt the runtime loader and staged it into the UFS root.
  Extracting `/libexec/ld-elf.so.1` with `ufs-inject cat` verifies its bytes match
  `build/x86_64/ld-elf.so.1`, not an earlier cached loader.

## Release gate still blocked

The original unmodified gate was rerun on the rebuilt image, then reused for KVM/4:

```text
sh tests/boot/0.1.0-ufs-gate/run.sh --arch x86_64 --accel kvm --smp 2 \
  --out /tmp/opencode/dtrace-r07-release-kvm2
sh tests/boot/0.1.0-ufs-gate/run.sh --arch x86_64 --accel kvm --smp 4 \
  --reuse-image build/s786/x86_64/0.1.0-ufs-esp.img \
  --disk build/x86_64/0.1.0-ufs-root.img --out /tmp/opencode/dtrace-r07-release-kvm4
```

Both fail at `stage=session`: `/bin/ssh-keygen` writes to `0x400000597970` and is
killed by a page fault (`err=0x6`). Console login reaches the shell prompt; the fault
prevents completion of session/SSH acceptance. The gate's assertions were not weakened.

For the newly built and extracted artifacts:

* Loader SHA-256:
  `776f1c0ffeea6b603d63101b16a4b0bddf6827c3d9062e8dab3f248275797eee`.
* `libcrypto.so.3` SHA-256:
  `b831200dbbacd0aca0963fcd56b42a76f3d670e1a5fc542bea916eb8ce4956ad`.
* KVM/4 runtime loader entry is `0x20003c004030`; ELF entry is `0x4030`, so the
  loader bias is `0x20003c000000`. Fault PC `0x20003c00b2a5` corresponds to ELF
  `0xb2a5`, `LiveApplier::write64`: `mov %rdx,(%rsi)`.
* In this actual libcrypto artifact, ELF address `0x597970` is local symbol
  `standard_methods`, in `.data` (`PROGBITS`, address `0x597960`, size `0x3a00`).
  Its `.bss` starts at `0x59b6d0`. Thus this reproduction should not be assumed
  to be a remaining write to anonymous BSS without further analysis.
* The relevant RW `PT_LOAD` has offset `0x594960`, virtual address `0x597960`,
  file size `0x3d68`, memory size `0x7590`.

The TCG/4 gate was also run unchanged with the same image. It fails earlier at
`stage=ufs-mount`: the default CPU yields weak/unqualified entropy and bootstrap
services report `resource temporarily unavailable`. This is a separate outcome,
not evidence that the KVM fault is fixed.

Adjacent raw serial, manifests, program headers, section listing, relocation instruction
and check logs preserve these results. See `r07-artifacts.json` for the compared hashes.
The loader owner needs this remaining relocation/data-page reproduction before release
qualification can be declared green. DTrace is still not fully accepted or merged.
