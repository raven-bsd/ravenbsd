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

`PROC_EXEC(request)` takes one user pointer. Fields are little-endian 64-bit words, with byte
offsets from the start of the request:

| Byte offset | Field | Meaning |
|---:|---|---|
| 0 / 8 | `image`, `image_len` | Legacy: user ELF pointer and length. File form: native handle and zero. |
| 16 / 24 | `path`, `path_len` | Path bytes for `AT_EXECFN`. |
| 32 / 40 | `argv`, `argc` | Pointer to an array of NUL-terminated string pointers and its count. |
| 48 / 56 | `envp`, `envc` | Environment string-pointer array and its count. |
| 64 / 72 | `close_list`, `close_count` | Close-list word array and its count. |
| 80 | `flags` | `CWD = 0x1`, `FILE = 0x2`, `SCRIPT = 0x4`, `FD_ACTIONS = 0x8`. |
| 88 / 96 | `cwd`, `cwd_len` | Absolute working-directory bytes for `AT_RAVEN_CWD`, read only with `CWD`. |
| 104 / 112 / 120 | `script_handle`, `prefix`, `prefix_len` | Held script and its exact parsed prefix, read only with `SCRIPT`. |

| Form | Flags without `FD_ACTIONS` | Required record size |
|---|---|---:|
| Legacy caller image | `0x0` / `0x1` | 88 / 104 bytes |
| Held ELF | `0x2` / `0x3` | 88 / 104 bytes |
| Held interpreter plus script | `0x6` / `0x7` | 128 bytes in both cases |

`SCRIPT` and `FD_ACTIONS` require `FILE`. The script trailer starts at byte 104 even when the
cwd words are ignored. Unknown flags or invalid field shapes return `EINVAL`; a truncated
required extension or inaccessible user range returns `EFAULT`. The path and cwd are limited
to 4096 bytes each. `argv` and `envp` each allow 4096 pointers, each NUL-terminated string is
limited to 64 KiB including its terminator, and both vectors together allow 128 KiB of string
bytes including terminators. The script prefix is 3–4096 bytes, and the close list allows
65,536 entries.

Without `FD_ACTIONS`, each close-list word is an untagged 32-bit native handle, and an actual
close is also a public descriptor close for POSIX lock purposes. With `FD_ACTIONS`, bits 0–31
are the handle and bit 32 (`EXEC_FD_RELEASE`) retires it at commit. Bit 33 (`EXEC_FD_UNLOCK`)
releases POSIX process locks for a committed public close, including when a duplicate survives
and the native handle stays open. At least one action bit is required; any other high bit is
invalid. Releases and public closes are each deduplicated.

### Compatibility and file form (E06)

The legacy request is unchanged: flags `0` or `EXEC_FLAG_CWD` carry a caller image pointer and
nonzero `image_len` (at most 16 MiB); words 11–12 carry the cwd extension when bit 0 is set.

`EXEC_FLAG_FILE` (bit 1) is opt-in and cannot overlap the legacy form because `image_len` must be
zero. Word 0 is then one held native scheme-file handle. An ordinary `SchemeFile` needs `READ`;
an execute-only description needs `EXEC` and gives the caller no read access. Both exclude
`WRITE`. Invalid, writable or unrelated handles fail with `EBADF`. A detached mount or stale
backing can return `ESTALE`.
The operation starts at file offset zero and uses
positional reads, so the open-file-description cursor is unchanged. The libc wrapper opens a
pathname through `file:` and adds that temporary handle to `close_list`; `fexecve` pins the
counted libc `OfdRef` and stats it with `fstat_ofd`, without resolving the public fd again.

Libc submits the original file first. On pathname `ENOEXEC`, it can inspect at most 4096 bytes
for `#!` using that same held description. It resolves a relative interpreter against the
actual cwd and namespace, then submits both handles with argv ordered as interpreter, one
optional argument, script name, and the original arguments after `argv[0]`. The kernel checks
both files and rereads the prefix under a text hold. The interpreter must be an ELF, so a nested
script is rejected. The script must be readable. `fexecve` does not retry by pathname; the
plain-text `execvp` shell fallback is a separate libc behavior. The Rust runtime's `execve`
submits one file request and closes its temporary handle on error. It marks that handle for
release only, and marks explicit public closes for both release and unlock.

## File preparation and commit

1. Follow the held broker description to its pinned mount and provider origin. Acquire a
   private `READ|EXEC` text grant before kernel metadata reads. A live writer is rejected
   with `ETXTBSY`. The loader holds the grant through the switch.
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
5. Reserve the sibling list, aliases and lock plan. `begin_commit` compares the credential
   snapshot and checks both files' rights lineages, mount and provider liveness, backing
   identity, size and generation under the final authorization interlock. No provider call
   runs under that interlock. It publishes `Transition::Retiring` with the current thread ID
   while process state and credential guards exclude concurrent admission.
6. Quiesce siblings, honor deferred exit, retire signed tracing hooks and process outgoing
   robust lists. Swap the root and aliases, activate CR3 or TTBR0 and update the surviving
   thread's cached root before dropping the old space. Apply record-lock and handle actions,
   reset signal handlers, TLS, alternate stack and heap, and publish command metadata.
   The owning syscall installs the new registers on its own saved frame. A competing exit
   after retirement starts records its first status for that owner to honor before user return.
   A preparation error leaves the old image, siblings, IDs, signal state and descriptors intact.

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
    the old frames/page tables, close the explicit and `O_CLOEXEC` handles and publish the
    new entry/stack. Both forms preserve the blocked mask and discard pending signals whose
    former disposition was caught. Ignored `SIGCHLD` returns to the default disposition.
5. The syscall-return path initializes the saved user frame with the new entry and stack.
    It passes the initial stack pointer in `rdi` on x86_64 or `x0` on AArch64. On success
    the call never returns.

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
| `AT_RAVEN_CWD` | request cwd or 0 | request cwd or 0 | request cwd or 0 |
| `AT_RAVEN_LIBC` | 0 | 0 | `/usr/lib/libc.so.1` boot initfs archive offset, or 0 if absent |

The table names the selected biases; they need not be identical across launches. `AT_PHDR`
is required for a dynamic main: an image whose program-header table is not covered by a
`PT_LOAD`/`PT_PHDR` is rejected
with `ENOEXEC`. The interpreter path must be absolute; the kernel looks it up in the boot initfs
only (there is no userspace file server call in this path).

The interpreter entry contract (C74g's `ld-elf.so.1`) is: enter `_rtld_start` with the C8 stack
pointer in `rsp`, parse `argc`/`argv`/`envp`/auxv, use `AT_PHDR`/`AT_PHNUM` for the
already-mapped main (do not re-map it), use `AT_BASE` as the loader's own load bias, resolve the
`DT_NEEDED` closure through the file scheme, and transfer to `AT_ENTRY` on the original stack.
The loader uses the kernel-supplied initfs offset to bootstrap libc before resolving ordinary
dependencies. `AT_BASE` is a load bias: the interpreter's file offset zero is mapped at that
bias plus the virtual address of its offset-zero `PT_LOAD`.

The aarch64 path uses the same generic exec code; its trap-frame installer writes the new
`elr` and `sp` and supplies the entry stack pointer in `x0`. The parity case is `dynamic-exec-aarch64`, with an
`aarch64-unknown-none-softfloat` static launcher and the same auxv contract. It passes against
the real `build/aarch64/sysroot` (`libc.so.1` and `ld-elf.so.1` from `cargo xtask libc-pack`
and `libc-link`), with serial `dynamic-exec: launching`, `svcd: settled`, `init exited (0)`.
The aarch64 dlopen path is covered by `libc-dynamic --arch aarch64` (`libc ok`, `tls ok`,
`iterate ok`, `dlclose ok`, `version ok`), and the 5.1 C cases by `libc-hello`, `libc-stdio`
and `libc-time --arch aarch64`. The Pi 4 board remains UNVERIFIED; K97c owns the Pi 4 dynamic
boot.

## Identity and handles

The process id, parent, process group, session, credentials, namespace and handle table are
preserved. `Platform::with_exec_fds` excludes concurrent descriptor changes and pins the
live open file descriptions (OFDs), including a selected image whose public fd has been
closed and reused. It refreshes socket state outside the table lock. A data or event handle
is released only if no surviving descriptor needs it. A committed public close releases the
process's POSIX record locks on that file even if a duplicate survives. Releasing a temporary
loader reference alone leaves those locks intact. `flock` follows the OFD to its last close.
Libc owns `FD_CLOEXEC` for its pipes, so `dup` and `F_SETFD` can change
it independently of the endpoint. Pipe ends created by raw callers with `O_CLOEXEC` are still
discovered from their endpoint flag and closed automatically.

`AT_UID`/`AT_EUID`/`AT_GID`/`AT_EGID` come from the preserved credentials; `AT_SECURE` is zero.
Applying executable setuid/setgid bits on exec is a follow-up (the spawn path uses
`PROC_EXEC_CRED` for a new child).

## Loading a new child from a held file

`PROC_EXEC_CRED(child, file, EXEC_CRED_LOAD | optional EXEC_NOSUID, out, 56)`
requires ADMIN on a fresh child and a readable or execute-only file without
write authority. `EXEC_CRED_IMAGE` remains the separate S882 interface for
caller-supplied objects. On success `out` contains seven little-endian u64s:
initial PC, main entry, PHDR, PHNUM, interpreter bias, initfs libc offset
(zero if absent), and secure mode. Ignore the buffer on failure.

The kernel builds a separate address space with sigcode. Ordinary files use
the exec metadata bound, trusted interpreter and managed ranges above. Only
partial pages require private file bytes. The kernel checks the child's
address-space limit, unchanged IDs, authority and generation before installing
the space, alias index and program break. Either the pinned mount or the
caller can suppress set-ID. Elevated loads retain S882: a bounded full reread,
temporary kernel image objects for main and interpreter, and a private page
rebind of each planned page. Text holds survive the rebind. The first thread
must use the verified entry and stack argument. Its private stack is detached
from constructor aliases before the kernel checks and rewrites secure auxv,
including any supplied bootstrap libc offset. The kernel publishes each
rebound executable frame to the instruction cache before installing the
replacement translation on AArch64. A fresh sealed child's constructor can
add non-executable setup mappings before first start, including the private
stack and a read-only descriptor block. External replacement, shared writes,
protection changes and unmaps are refused. A sealed fork keeps the separate
continuation and range checks.

| Production caller | Source and policy |
|---|---|
| libc `posix_spawn` / `posix_spawnp` (`RtLoader`) | Held file, mount set-ID policy. `CommandSys` resolves the PID and applies group and signal setup before thread admission. |
| `make`, `atd`, `crond` | Borrowed open executable, mount set-ID policy; caller closes on either result. |
| init service manager | Held persistent executable with manifest exec name and set-ID suppressed; separate verified boot archive path. Namespace and service grants still go through `GrantSys`. |
| `raven_rt::spawn`, `getty`, `su` | Archive first, held file on missing entry only. Preserve existing identity on fallback. |
| `doas`, `man` pager | Held file, preserve the identity selected by the caller. |
| `devd`, runtime attribute helpers | Initfs entries, including driver and service grant hooks. |
| Explicit `spawn_image*` APIs | Caller-provided bytes and optional interpreter; attributed credentials still require S882. `spawn_managed_file` borrows a held file and suppresses set-ID. |

All sources share the start path. It transfers descriptors and event handles,
packs cwd, argv, environment and auxv, publishes the command and starts the
first thread. On failure it waits on the unstarted child to reap its mappings
and handles, then closes the process handle. Successful children retain the
normal wait and job-control paths.

## Shared libraries: `MAP` with `ELF_WINDOW`

The loader uses the successful search open for the entire load. For a held
readable file with no write authority, `MAP(SELF_PROC, file, offset, addr,
len, map::pack(protection, flags))` accepts two private forms:

| Flags | Range and protection | Purpose |
|---|---|---|
| `ELF_WINDOW` (`64`) | Offset and address zero, 4096 bytes, read-only | Acquire an RX text grant before reading ELF metadata. The temporary VMA has a read-only ceiling and is released on return from the load. |
| `ELF_WINDOW \| FIXED \| REPLACE` | Page-aligned address and length, final nonzero protection, W^X | Replace only an anonymous `PROT_NONE` reservation. Offset bits 12 and above identify the first file page. Low bits zero select full pages; 1–4095 select that many initialized bytes of one page. |

`ld-elf.so.1` reserves the entire object at the kernel's randomized mmap
hint. The loader keeps gaps inaccessible, maps complete file pages directly
and uses anonymous overlays for whole BSS pages. A split file/BSS boundary
gets a zero-filled private page containing just the requested prefix.
The kernel checks the file size and prepares the prefix before installing
the final protection. An executable boundary retains its text grant.
Full pages retain their grant, including the existing namespace mount lease,
after descriptor close. Clean file frames can be shared across different
biases. Writable data and GOT pages are private COW. RELA and RELR writes
must fit in a writable, non-executable load segment. RELRO follows IFUNC
resolution. TLS templates, dynamic entries and RELRO pages are checked
against the object's segments. Object unload and failed loads release the
whole reservation. Only placement collisions allow a bounded retry.

The kernel follows the pinned mount origin and checks `noexec`, lineage,
provider, regular-file identity, size and generation. It sends a private
`OP_FILE_MAP` for the aligned window and requested protection, then
revalidates authority before publication. Shared objects require read
access; the main executable's mode check is separate.

| Source | Mapping and failure policy |
|---|---|
| `fsd-ufs` | Managed private grants; active writers exclude text (`ETXTBSY`). No ordinary bulk text `PREAD`. |
| `ramfsd` | Managed private grants with writer exclusion on the live inode. |
| `initfsd` | Managed private views of regular files from the immutable archive. |
| `vfsd` | Relays file mapping requests. For an open with a bound final OFD the kernel uses that provider and keeps the namespace lease. |
| Boot `Handle::INITFS` | Verified interpreter and optional `AT_RAVEN_LIBC` bootstrap. The loader maps libc directly, zeroes the suffix by private COW, and stops on a failed supplied offset. With no offset, normal dependency search applies. |
| Unsupported providers | Missing controller or mapping support, denial, stale authority, malformed reply, I/O and allocation errors fail the mapping. There is no copy retry. |

For trusted startup, `LD_DEBUG=files` emits `ld-map:` with the resolved path,
source (`file` or `initfs`), base, header reads, step count, full file bytes,
whole BSS bytes, boundary pages and initialized boundary bytes (`copy_bytes`).
`bootstrap_cow_bytes` counts the complete initfs pages copied by suffix
zeroing, including that prefix. Do not add these two counters together.
These are plan counts; device reads, residency and cross-process sharing
require separate target measurements. Secure startup ignores both
`LD_LIBRARY_PATH` and `LD_DEBUG`.

## Internal file operations and cancellation

The kernel checks each reply against the original operation before exposing a result.
A positional read returns only the reported prefix within the capture. The loader loops on
short reads and returns `EIO` on premature EOF. `FSTAT` returns exactly 64 inline bytes.
A private map requires one eight-byte attachment record and a grant covering the requested
window and protections. The kernel keeps that grant outside the caller's handle table.
Native error replies carry no result or attachments. Invalid reply shapes yield `EPROTO`.

Reply, interruption and peer death compete for one completion. Interruption returns `EINTR`.
Withdrawal from the queue frees the capture; after delivery it stays accessible to the
provider until retirement, with copyback disabled. A late reply gets `EIO` and consumes
the request handle. Provider death during the read wakes the client with `EIO`.

Demand-paged syscall buffers are prepared in the direction of access over the operation's
validated span. Pager waits and private write faults precede locked copies. Capture copyback
rechecks the root, permissions, leaf, pinned frame and shared mapping identity.

## Limits

* Siblings are retired at commit and concurrent commits or thread admission observe the
  `pending_exec` gate (`EBUSY` for a second commit). Internal request cancellation does not
  implement a general reset of unrelated service registrations when a server execs.
* The legacy memory-image request stays capped at 16 MiB and copies caller bytes. The file form
  copies no whole image: metadata is at most 64 KiB, each planned file range must end within
  `MAX_EXEC_IMAGE` (16 MiB), and the >8 MiB dynamic PIE control maps nine MiB of file payload
  through the managed plan.
* A held file must be executable under the effective credentials, and execute-only authority
  does not grant data access. Mount `noexec` rejects execution with `EACCES`; `nosuid` travels
  with the held mount policy. The same-PID route preserves IDs even when set-ID execution is
  allowed by the mount.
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
RAVEN_QT_SMP=4 cargo xtask qtest --case p4-exec-vm-e06 --arch x86_64
python3 tests/fixtures/k55-ufs/exec-vm/check-same-pid.py build/qtest/p4-exec-vm-e06.log
RAVEN_QT_SMP=4 cargo xtask qtest --case p4-exec-vm-e06 --arch aarch64
python3 tests/fixtures/k55-ufs/exec-vm/check-same-pid.py build/qtest/p4-exec-vm-e06.log
cargo xtask qtest --case exec-traced --arch x86_64
cargo xtask qtest --case exec-traced-aarch64 --arch aarch64
cargo xtask qtest --case ipc-lifecycle --arch x86_64
cargo xtask qtest --case exec-large --arch x86_64
cargo xtask qtest --case fexecve-fd --arch x86_64
cargo xtask qtest --case dynamic-exec --arch x86_64
cargo xtask qtest --case dynamic-exec-aarch64 --arch aarch64
cargo xtask qtest --case libc-dynamic --arch aarch64
cargo xtask qtest --case libc-hello --arch aarch64
cargo xtask qtest --case libc-stdio --arch aarch64
cargo xtask qtest --case libc-time --arch aarch64
```

`exec-file` and `exec-file-aarch64` cover exact-size and rejected native records, close-list
aliases, loader rejection and trusted bootstrap libc, non-root relative ELF and script exec,
a renamed unlinked `fexecve` with an unchanged shared cursor, rollback with live siblings and
CLOEXEC descriptors, and a 9 MiB dynamic PIE with BSS and private image COW checks. A separate
small PIE exercises copied RX tail zero fill and writer exclusion through overlapping execs,
fork, failed replacement, final unmap and exit. The split audit uses the tail's grant in a
scratch mapping because the executable tail itself is a single page. `fexecve-fd` keeps the
negative descriptor rows (closed/invalid/writable/duplicated-writable/non-executable/offset/directory).
`exec-large` covers the libc pathname request with a >8 MiB static image; `proc-exec-arg`
covers late-stack `E2BIG` preserving a legacy-request sibling.

`p4-exec-vm-e06` compares same-PID staged and held-file exec of one persistent UFS fixture.
It checks sparse demand, COW and zero-fill, overlapping clean text, reuse after the last client
exits, writer exclusion and readmission, and refault after pressure. Check each serial file
before the next run replaces it. `e06-resources` enables root-triggered owner and residency
observations; `e06-stack` measures writes below the saved frame through syscall return and
includes the saved frame and any higher entry frames in the total. `e06-audit` counts heap
attempts by the retiring thread through register installation. The signed tracing cases
also require native exec observation and signed-session retirement. The independent
`p4-exec-vm` case exercises spawn.

`dynamic-exec` builds a normally linked PIE with `PT_INTERP` and `DT_NEEDED libc.so.1`, embeds it
in a static launcher, and runs the launcher as a `libc-test` service. The launcher replaces itself
through `PROC_EXEC`; the expected serial is `dynamic-exec: launching`, `svcd: settled`,
`init exited (0)`. The fixture's shape check fails if the target is not `ET_DYN`, has no
`PT_INTERP /usr/libexec/ld-elf.so.1`, or does not need `libc.so.1`. `dynamic-exec-aarch64` is the
same check for the aarch64 sysroot (`cargo xtask libc-pack/libc-link --arch aarch64`). The
real-libc aarch64 plugin transcript is `libc-dynamic: libc ok`, `libc-dynamic: tls ok`,
`libc-dynamic: iterate ok`, `libc-dynamic: plug fini`, `libc-dynamic: dlclose ok`,
`libc-dynamic: version ok`, `init exited (0)`.

The fixture creates a plain pipe, an `O_CLOEXEC` pipe and a pipe named in the explicit close
list, records its identity in the environment, runs a bad image and an oversized raw request
(both must leave it alive), then replaces itself with `/exec-child`. The child verifies argv,
the environment, pid/pgid/sid/credentials, the surviving pipe, and `EBADF` on both closed pipes.
Host tests for the request packing are in `userland/rt/src/exec_ut.rs`.
