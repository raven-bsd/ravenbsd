<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->

# Same-pid exec (`execve`)

`raven_rt::exec::execve` and libc `execve`/`fexecve` replace the calling process through
`PROC_EXEC` (`0x6a`) using a held file. `exec_image` retains the memory-image form.

S81 extends the same path to dynamic userland: an `ET_DYN` main with `PT_INTERP` maps the
interpreter from the boot initfs, builds the dynamic auxiliary vector and transfers control to
the interpreter entry. This is the normal launch path for a dynamically linked executable; no
explicit `ld-elf.so.1 <program>` invocation is involved.

## Request

`PROC_EXEC(request)` takes one user pointer to this `#[repr(C)]` request (88 bytes, all fields
`u64`, optionally followed by a 16-byte cwd extension):

| Field | Meaning |
|---|---|
| `image`, `image_len` | legacy: ELF bytes in the caller's address space; file form: held file handle and zero |
| `path`, `path_len` | path spelling for `AT_EXECFN` |
| `argv`, `argc` | user pointer array of NUL-terminated string pointers |
| `envp`, `envc` | environment pointer array |
| `close_list`, `close_count` | handle values to close before the new image starts |
| `flags` | bit 0 `EXEC_FLAG_CWD`, bit 1 `EXEC_FLAG_FILE`, bit 2 `EXEC_FLAG_SCRIPT`; other bits `EINVAL` |
| extension `cwd`, `cwd_len` | `AT_RAVEN_CWD`, present only with `EXEC_FLAG_CWD` |
| script extension at byte 104 | held script handle, prefix pointer, prefix length; file form only |

### Compatibility and file form (E06)

The legacy request is unchanged: flags `0` or `EXEC_FLAG_CWD` carry a caller image pointer and
nonzero `image_len` (at most 16 MiB); words 11–12 carry the cwd extension when bit 0 is set.

`EXEC_FLAG_FILE` (bit 1) is opt-in and cannot overlap the legacy form because `image_len` must be
zero. Word 0 is then one held native scheme-file handle. The kernel accepts only a live
`SchemeFile` handle with the `READ` right and without `WRITE`; any other handle, including a
writable descriptor, fails with `EBADF`. The operation starts at file offset zero and uses
positional reads, so the open-file-description cursor is unchanged. The libc wrapper opens a
pathname through `file:` and adds that temporary handle to `close_list`; `fexecve` pins the
counted libc `OfdRef` and stats it with `fstat_ofd`, without resolving the public fd again.

Libc submits the original file first. On pathname `ENOEXEC` it inspects at most 4096 bytes for
`#!`, resolves the interpreter against `cwd`, rewrites `argv`, and submits both held handles.
The kernel checks the script's execute permission and rereads the prefix under a text hold. The
main handle must contain an ELF, so a nested script is rejected. Neither the script prefix nor a
legacy memory-image request authorizes a credential transition.

## File preparation and commit

1. Acquire a private `READ|EXEC` text grant from the held file's provider before any FSTAT or
   metadata read. This is the E02 authority: a live writer is rejected with `ETXTBSY`, and the
   grant stays held through the switch.
2. `FSTAT` the held object into a kernel buffer, require a non-empty regular file and apply the
   effective-credential execution-mode check used by `PROC_EXEC_CRED`. Check the inode and size
   against the backing, then read only
   the bounded ELF header/program-header/interpreter metadata (first page plus the required
   prefix, at most 64 KiB) through a kernel-owned capture. No image-sized user copy or `Vec`
   exists on this path.
3. Parse with the shared `raven-elf` validator. Keep `PT_INTERP` anchored to the trusted boot
   initfs (`ET_DYN`, no nested interpreter, at most 2 MiB), map that interpreter with the
   initfs plan and publish its executable pages (including ARM64 cache maintenance), and build
   `AT_PHDR`/`AT_BASE`/`AT_ENTRY`/`AT_PHNUM`/libc identity as before.
4. Plan the main image with `plan_load_in` and iterate `LoadPlan::ranges()`. Whole file pages
   become private managed `FileMapGrant` mappings through the E03 VM (`map_memobj`); each
   mapped window is checked against its grant offset, length, mode and effective rights.
   Copy tails use bounded positional reads into private zero-tailed pages. An executable tail
   retains its text hold through fork, replacement and the last unmap; it has no pager backing.
   Zero steps map anonymously. Build the stack and all auxv/argv/envp before commit.
5. Recheck the held descriptions' authorization metadata after preparing the stack. The commit
   gate checks the backing sequence and prepared credential snapshot before retiring any thread.
   `exec_committing` closes concurrent exec commits, credential change and `THREAD_CREATE`
   admission, then the
   sibling snapshot is marked for retirement. Only after all fallible preparation succeeded are
   siblings quiesced, the root swapped under the state/address-space locks, the old space freed,
   listed and CLOEXEC handles/pipe ends closed once, signal state reset, tracing hooks retired,
   command metadata updated and the break/exec context published. A concurrent process exit
   before the swap leaves the dead slot empty; a failed preparation preserves the old image,
   siblings, ids, signal state and descriptors.

Legacy memory-image requests still copy caller bytes, but now perform every fallible step before
sibling retirement as well. A live sibling is only retired after the image, grants, address
space and stack are ready.

## Legacy replacement sequence

1. Copy and validate the request (`EINVAL`, `E2BIG`, `EFBIG`, `EFAULT`).
2. Parse the ELF with the shared `raven-elf` validator. `ET_EXEC` maps at its link addresses;
   `ET_DYN` maps at a randomized main-image bias.
   If the image declares `PT_INTERP`, read the interpreter from the boot initfs, parse it as
   `ET_DYN`, map it at a randomized interpreter bias, and reject a missing, nested or
   malformed interpreter with `ENOENT`/`ENOEXEC`. Plan both images with `plan_load_biased`.
3. Build a **fresh** `UserAddressSpace`: load the interpreter (if any) and the main segments,
   then build the C8 argv/envp/auxv stack (256 KiB, `ARG_MAX` 128 KiB) with the process's current
   uid/euid/gid/egid in the auxiliary vector.
4. Only after every fallible step succeeded: take the commit gate, retire siblings, swap the
   process's address space, activate the new root, update the current thread's cached root, free
   the old frames/page tables, close the explicit and `O_CLOEXEC` handles, clear pending
   signals, and publish the new entry/stack.
5. The syscall-return path installs the entry/stack on the saved user frame and clears the
   general registers. On success the call never returns.

On any error before commit the temporary address space is dropped, the old image and registers
stay intact, siblings remain runnable and the error is returned. The qtest proves ELF-parser,
plan, grant, stack and memory-pressure failures leave the old process running.

## Dynamic image contract (S81)

The kernel owns the load biases and the initial auxiliary vector; the loader owns the
`DT_NEEDED` closure and relocations. The two halves meet on these exact values:

| Value | Static `ET_EXEC` | `ET_DYN` (no `PT_INTERP`) | `ET_DYN` + `PT_INTERP` |
|---|---|---|---|
| main load bias | 0 | `MAIN_PIE_BASE` | `MAIN_PIE_BASE` |
| interpreter load bias | — | — | `INTERP_BASE` |
| `AT_PHDR` | main PHDR | main PHDR + main bias | main PHDR + main bias |
| `AT_PHENT` | 56 | 56 | 56 |
| `AT_PHNUM` | main `e_phnum` | main `e_phnum` | main `e_phnum` |
| `AT_BASE` | 0 | 0 | `INTERP_BASE` |
| `AT_ENTRY` | main `e_entry` | main `e_entry` + main bias | main `e_entry` + main bias |
| initial PC | main entry | main entry | interpreter `e_entry` + `INTERP_BASE` |
| `AT_EXECFN` | request path | request path | request path |

The table names the selected biases; they need not be identical across launches. `AT_PHDR`
is required for a dynamic main: an image whose program-header table is not covered by a
`PT_LOAD`/`PT_PHDR` is rejected
with `ENOEXEC`. The interpreter path must be absolute; the kernel looks it up in the boot initfs
only (there is no userspace file server call in this path).

The interpreter entry contract (C74g's `ld-elf.so.1`) is: enter `_rtld_start` with the C8 stack
pointer in `rsp`, parse `argc`/`argv`/`envp`/auxv, use `AT_PHDR`/`AT_PHNUM` for the
already-mapped main (do not re-map it), use `AT_BASE` as the loader's own load bias, resolve the
`DT_NEEDED` closure through the file scheme, and transfer to `AT_ENTRY` on the original stack.
The kernel does not map or resolve `libc.so.1`; that remains the loader's job.

The aarch64 path uses the same generic exec code; its trap-frame installer writes the new
`elr` and `sp` and clears `x0`-`x30`. The parity case is `dynamic-exec-aarch64`, with an
`aarch64-unknown-none-softfloat` static launcher and the same auxv contract. It passes against
the real `build/aarch64/sysroot` (`libc.so.1` and `ld-elf.so.1` from `cargo xtask libc-pack`
and `libc-link`), with serial `dynamic-exec: launching`, `svcd: settled`, `init exited (0)`.
The aarch64 dlopen path is covered by `libc-dynamic --arch aarch64` (`libc ok`, `tls ok`,
`iterate ok`, `dlclose ok`, `version ok`), and the 5.1 C cases by `libc-hello`, `libc-stdio`
and `libc-time --arch aarch64`. The Pi 4 board remains UNVERIFIED; K97c owns the Pi 4 dynamic
boot.

## Identity and handles

The process id, parent, process group, session, credentials, namespace and handle table are
preserved. Libc includes a data or event handle in `close_list` only when no surviving descriptor
in the snapshot needs it. Libc owns `FD_CLOEXEC` for its pipes, so `dup` and `F_SETFD` can change
it independently of the endpoint. Pipe ends created by raw callers with `O_CLOEXEC` are still
discovered from their endpoint flag and closed automatically.

`AT_UID`/`AT_EUID`/`AT_GID`/`AT_EGID` come from the preserved credentials; `AT_SECURE` is zero.
Applying executable setuid/setgid bits on exec is a follow-up (the spawn path uses
`PROC_EXEC_CRED` for a new child).

## Limits

* Siblings are retired at commit and concurrent commits or thread admission observe the
  `exec_committing` gate (`EBUSY` for a second commit). There is still no reset of in-flight IPC
  client/server requests or capture slots; a server that execs needs an IPC-state reset ticket.
* The legacy memory-image request stays capped at 16 MiB and copies caller bytes. The file form
  copies no whole image: metadata is at most 64 KiB, each planned file range must end within
  `MAX_EXEC_IMAGE` (16 MiB), and the >8 MiB dynamic PIE control maps nine MiB of file payload
  through the managed plan.
* The file request requires read access. An execute-only open and mount-level `noexec`/`nosuid`
  propagation are not implemented by this filesystem/exec ABI. The same-PID route never applies
  set-ID bits.
* The interpreter is read from the boot initfs and capped at 2 MiB; a missing interpreter is
  `ENOENT`, a non-`ET_DYN`/nested interpreter is `ENOEXEC`, and an oversized interpreter is
  `EFBIG`. The kernel does not load `DT_NEEDED` libraries; the interpreter does.
* Dynamic main images are `ET_DYN`. A static-PIE `ET_DYN` without `PT_INTERP` is also accepted.
* `Process.path` keeps the original `/init` spelling; `AT_EXECFN` and argv carry the new path.
* The exposed clients are `userland/rt` and libc `execve`/`fexecve`; the kernel
  `PROC_EXEC`/`execve` path is the contract. There is no userspace process server.

## Tests

```
cargo xtask qtest --case proc-exec --arch x86_64
cargo xtask qtest --case proc-exec-arg --arch x86_64
cargo xtask qtest --case proc-exec-arg-aarch64 --arch aarch64
cargo xtask qtest --case exec-file --arch x86_64
cargo xtask qtest --case exec-file-aarch64 --arch aarch64
cargo xtask qtest --case p4-exec-vm-e06 --arch x86_64
cargo xtask qtest --case p4-exec-vm-e06 --arch aarch64
cargo xtask qtest --case exec-large --arch x86_64
cargo xtask qtest --case fexecve-fd --arch x86_64
cargo xtask qtest --case dynamic-exec --arch x86_64
cargo xtask qtest --case dynamic-exec-aarch64 --arch aarch64
cargo xtask qtest --case libc-dynamic --arch aarch64
cargo xtask qtest --case libc-hello --arch aarch64
cargo xtask qtest --case libc-stdio --arch aarch64
cargo xtask qtest --case libc-time --arch aarch64
```

`exec-file` and `exec-file-aarch64` exercise the file request end to end: malformed metadata,
a plan-only range rejection, writer exclusion (`ETXTBSY`), stack failure with live CLOEXEC
descriptors and sibling preservation, script optional-argument/relative-interpreter/recursion
rules, a renamed unlinked `fexecve` descriptor whose shared cursor stays at offset 32, signal
reset, memory-pressure failure with handle cleanup, and a 9 MiB dynamic PIE with
`PT_INTERP /libexec/ld-elf.so.1`. `fexecve-fd` keeps the negative descriptor rows
(closed/invalid/writable/duplicated-writable/non-executable/offset/directory). `exec-large`
covers the libc pathname request with a >8 MiB static image; `proc-exec-arg` covers late-stack
`E2BIG` preserving a legacy-request sibling.

`p4-exec-vm-e06` compares same-PID staged and held-file exec of one persistent UFS fixture.
It checks sparse demand, COW and zero-fill, overlapping clean text, reuse after the last client
exits, and writer exclusion and readmission. The independent `p4-exec-vm` case exercises spawn.

`dynamic-exec` builds a normally linked PIE with `PT_INTERP` and `DT_NEEDED libc.so.1`, embeds it
in a static launcher, and runs the launcher as a `libc-test` service. The launcher replaces itself
through `PROC_EXEC`; the expected serial is `dynamic-exec: launching`, `svcd: settled`,
`init exited (0)`. The fixture's shape check fails if the target is not `ET_DYN`, has no
`PT_INTERP /libexec/ld-elf.so.1`, or does not need `libc.so.1`. `dynamic-exec-aarch64` is the
same check for the aarch64 sysroot (`cargo xtask libc-pack/libc-link --arch aarch64`). The
real-libc aarch64 plugin transcript is `libc-dynamic: libc ok`, `libc-dynamic: tls ok`,
`libc-dynamic: iterate ok`, `libc-dynamic: plug fini`, `libc-dynamic: dlclose ok`,
`libc-dynamic: version ok`, `init exited (0)`.

The fixture creates a plain pipe, an `O_CLOEXEC` pipe and a pipe named in the explicit close
list, records its identity in the environment, runs a bad image and an oversized raw request
(both must leave it alive), then replaces itself with `/exec-child`. The child verifies argv,
the environment, pid/pgid/sid/credentials, the surviving pipe, and `EBADF` on both closed pipes.
Host tests for the request packing are in `userland/rt/src/exec_ut.rs`.
