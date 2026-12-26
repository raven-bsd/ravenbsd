// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for stack layout, initfs spawning and file-image spawning.

use super::*;
use raven_abi::layout::x86_64::USER_END;
use std::cell::RefCell;

#[path = "../../../kernel/src/process/exec/spawn_policy.rs"]
mod spawn_policy;

#[test]
fn held_set_id_requires_trust_and_honors_both_suppressions() {
    use spawn_policy::transition;
    for mode in [0o4000, 0o2000, 0o6000] {
        assert_eq!(transition(mode, false, false, false), Err(Errno::EPERM));
        assert_eq!(transition(mode, true, true, false), Ok(0));
        assert_eq!(transition(mode, true, false, true), Ok(0));
        assert_eq!(transition(mode | 0o755, true, false, false), Ok(mode));
    }
    assert_eq!(transition(0o755, false, false, false), Ok(0));
}

#[test]
fn held_image_break_is_biased_page_aligned_and_checked() {
    use spawn_policy::image_end;
    assert_eq!(image_end(0x8000, [(0x2000, 1), (0, 0x1000)]), Ok(0xb000));
    assert_eq!(image_end(0, [(0x1000, 0x1000)]), Ok(0x2000));
    assert_eq!(image_end(1, [(u64::MAX, 1)]), Err(Errno::ENOEXEC));
}

#[test]
fn sealed_start_accepts_only_the_verified_bootstrap_offset() {
    assert_eq!(spawn_policy::bootstrap(0, Some(0x5000)), 0);
    assert_eq!(spawn_policy::bootstrap(0x1000, Some(0x5000)), 0x5000);
    assert_eq!(spawn_policy::bootstrap(0x1000, None), 0);
}

#[test]
fn private_rebind_publishes_only_valid_executable_frames() {
    let mut published = Vec::new();
    for (frame, prot, result) in [
        (0x3000, 3, Ok(())),
        (0x4000, 5, Ok(())),
        (0x5000, 7, Err(Errno::EPERM)),
        (0x6001, 5, Err(Errno::EINVAL)),
    ] {
        assert_eq!(
            spawn_policy::prepare_rebind(frame, prot, |address| published.push(address)),
            result
        );
    }
    assert_eq!(published, [0x4000]);
}

#[test]
fn sealed_child_allows_only_new_non_executable_setup_mappings() {
    use spawn_policy::constructor_map;
    assert_eq!(constructor_map(0, 3, false, false), Ok(()));
    assert_eq!(constructor_map(0, 1, true, false), Ok(()));
    assert_eq!(constructor_map(0, 3, true, false), Err(Errno::EPERM));
    assert_eq!(constructor_map(0, 5, false, false), Err(Errno::EPERM));
    assert_eq!(constructor_map(0, 1, false, true), Err(Errno::EPERM));
    assert_eq!(constructor_map(1, 1, false, false), Err(Errno::EPERM));
}

#[test]
fn sealed_first_start_binds_the_stack_argument_and_disallows_extra_thread_state() {
    use spawn_policy::start;
    assert_eq!(start(0x1000, 0x1000, false), Ok(()));
    assert_eq!(start(0x1000, 0x1010, false), Err(Errno::EPERM));
    assert_eq!(start(0x1000, 0x1000, true), Err(Errno::EPERM));
}

const TEST_TOP: u64 = 0x8000_0000;
const TEST_BUFFER: usize = 64 * 1024;
#[allow(clippy::too_many_arguments)]
fn build_stack(
    buffer: &mut [u8],
    top: u64,
    path: &str,
    args: &[&str],
    env: &[&str],
    cwd: &[u8],
    auxv: &[(usize, usize)],
    random: &[u8; RANDOM_LEN],
    platform: &str,
) -> Result<(usize, u64), SpawnError> {
    build_stack_in(
        |_| Ok(buffer),
        top,
        path,
        args,
        env,
        cwd,
        auxv,
        random,
        platform,
    )
}
const TEST_ID: ProcessIdentity = ProcessIdentity {
    uid: 1000,
    euid: 0,
    gid: 1000,
    egid: 0,
};

fn build(
    path: &str,
    args: &[&str],
    env: &[&str],
    auxv: &[(usize, usize)],
) -> (Vec<u8>, usize, u64) {
    let mut buffer = vec![0u8; TEST_BUFFER];
    let (offset, sp0) = build_stack(
        &mut buffer,
        TEST_TOP,
        path,
        args,
        env,
        b"/",
        auxv,
        &[0xAB; RANDOM_LEN],
        "x86_64",
    )
    .expect("stack image should fit");
    (buffer, offset, sp0)
}

fn base() -> u64 {
    TEST_TOP - TEST_BUFFER as u64
}

#[test]
fn temporary_stack_uses_only_the_initialized_suffix() {
    let path = "/usr/libexec/devd";
    let args = ["devd", "dtb", "launch"];
    let env = ["LANG=C"];
    let aux = [(AT_RANDOM, 0), (AT_EXECFN, 0)];
    let (full, offset, expected_sp) = build(path, &args, &env, &aux);
    let mut small = Vec::new();
    let (start, sp) = build_stack_in(
        |bytes| stack_scratch(&mut small, bytes),
        TEST_TOP,
        path,
        &args,
        &env,
        b"/",
        &aux,
        &[0xAB; RANDOM_LEN],
        "x86_64",
    )
    .unwrap();
    assert_eq!(sp, expected_sp);
    assert_eq!(start, 0);
    assert_eq!(small, &full[offset..]);
    println!("stack scratch {} -> {} bytes", STACK_SIZE, small.len());
    assert!(small.capacity() < 4096);
    assert!(stack_scratch(&mut small, STACK_SIZE + 1).is_err());
}

fn word(buffer: &[u8], address: u64) -> usize {
    let offset = usize::try_from(address - base()).unwrap();
    usize::from_le_bytes(buffer[offset..offset + WORD].try_into().unwrap())
}

fn bytes_at(buffer: &[u8], address: usize) -> Vec<u8> {
    let address = address as u64;
    let offset = usize::try_from(address - base()).unwrap();
    let end = buffer[offset..]
        .iter()
        .position(|&byte| byte == 0)
        .map(|length| offset + length)
        .unwrap();
    buffer[offset..end].to_vec()
}

fn elf_with_load(offset: u64, file_size: u64, trailing: u64) -> Vec<u8> {
    let mut header = vec![0u8; 64 + 56];
    header[0..4].copy_from_slice(b"\x7fELF");
    header[4] = 2;
    header[5] = 1;
    header[16..18].copy_from_slice(&2u16.to_le_bytes());
    header[18..20].copy_from_slice(&62u16.to_le_bytes());
    header[32..40].copy_from_slice(&64u64.to_le_bytes());
    header[54..56].copy_from_slice(&56u16.to_le_bytes());
    header[56..58].copy_from_slice(&1u16.to_le_bytes());
    header[64..68].copy_from_slice(&1u32.to_le_bytes());
    header[72..80].copy_from_slice(&offset.to_le_bytes());
    header[96..104].copy_from_slice(&file_size.to_le_bytes());
    header[104..112].copy_from_slice(&trailing.to_le_bytes());
    header
}

#[test]
fn staged_image_len_covers_the_loadable_extent_not_the_file_size() {
    let header = elf_with_load(0x1000, 0x2000, 0);
    assert_eq!(staged_image_len(&header, 0x100_0000), Ok(0x3000));
}

#[test]
fn staged_image_len_keeps_a_script_to_its_first_line() {
    let header = b"#!/usr/bin/sh -e\n";
    assert_eq!(staged_image_len(header, 0x100_0000), Ok(SHEBANG_STAGE));
}

#[test]
fn staged_image_len_rejects_an_extent_above_the_bound() {
    let header = elf_with_load(0, MAX_FILE_IMAGE as u64 + 1, 0);
    assert_eq!(
        staged_image_len(&header, MAX_FILE_IMAGE as u64 + 1),
        Err(SpawnError::TooLarge)
    );
}

#[test]
fn empty_args_use_the_path_as_argv_zero() {
    let (buffer, _, sp0) = build("/child", &[], &[], &[]);
    assert_eq!(word(&buffer, sp0), 1);
    assert_eq!(
        bytes_at(&buffer, word(&buffer, sp0 + WORD as u64)),
        b"/child"
    );
}

#[test]
fn one_argument_layout() {
    let (buffer, _, sp0) = build("/child", &["/child"], &[], &[]);
    assert_eq!(word(&buffer, sp0), 1);
    assert_eq!(
        bytes_at(&buffer, word(&buffer, sp0 + WORD as u64)),
        b"/child"
    );
}

#[test]
fn three_argument_layout() {
    let (buffer, _, sp0) = build("/child", &["a", "b", "c"], &[], &[]);
    assert_eq!(word(&buffer, sp0), 3);
    for (index, expected) in ["a", "b", "c"].iter().enumerate() {
        let pointer = word(&buffer, sp0 + WORD as u64 * (index as u64 + 1));
        assert_eq!(bytes_at(&buffer, pointer), expected.as_bytes());
    }
    assert_eq!(word(&buffer, sp0 + WORD as u64 * 4), 0);
}

#[test]
fn empty_strings_are_preserved() {
    let (buffer, _, sp0) = build("/child", &["", "x", ""], &[], &[]);
    assert_eq!(word(&buffer, sp0), 3);
    assert!(bytes_at(&buffer, word(&buffer, sp0 + WORD as u64)).is_empty());
    assert_eq!(
        bytes_at(&buffer, word(&buffer, sp0 + WORD as u64 * 3)),
        b"".to_vec()
    );
}

#[test]
fn env_pointers_follow_argv_null() {
    let (buffer, _, sp0) = build("/child", &["/child"], &["A=1", "B=2"], &[]);
    let argc = word(&buffer, sp0) as u64;
    let argv_null = sp0 + WORD as u64 * (1 + argc);
    assert_eq!(word(&buffer, argv_null), 0);
    let env0 = argv_null + WORD as u64;
    let env1 = env0 + WORD as u64;
    assert_eq!(bytes_at(&buffer, word(&buffer, env0)), b"A=1");
    assert_eq!(bytes_at(&buffer, word(&buffer, env1)), b"B=2");
    assert_eq!(word(&buffer, env1 + WORD as u64), 0);
}

#[test]
fn auxv_pairs_and_terminator() {
    let (buffer, _, sp0) = build("/child", &["/child"], &[], &[(6, 4096), (9, 0x400000)]);
    let argc = word(&buffer, sp0) as u64;
    let argv_null = sp0 + WORD as u64 * (1 + argc);
    let env0 = argv_null + WORD as u64;
    let env_null = env0;
    assert_eq!(word(&buffer, env_null), 0);
    let auxv0 = env_null + WORD as u64;
    assert_eq!(word(&buffer, auxv0), 6);
    assert_eq!(word(&buffer, auxv0 + WORD as u64), 4096);
    assert_eq!(word(&buffer, auxv0 + 2 * WORD as u64), 9);
    assert_eq!(word(&buffer, auxv0 + 3 * WORD as u64), 0x400000);
    assert_eq!(word(&buffer, auxv0 + 4 * WORD as u64), 0);
    assert_eq!(word(&buffer, auxv0 + 5 * WORD as u64), 0);
}

#[test]
fn at_random_points_at_sixteen_bytes() {
    let (buffer, _, sp0) = build("/child", &["/child"], &[], &[(25, 0)]);
    let argc = word(&buffer, sp0) as u64;
    let argv_null = sp0 + WORD as u64 * (1 + argc);
    let auxv0 = argv_null + 2 * WORD as u64;
    let pointer = word(&buffer, auxv0 + WORD as u64);
    let offset = usize::try_from(pointer as u64 - base()).unwrap();
    assert_eq!(buffer[offset..offset + RANDOM_LEN], [0xAB; RANDOM_LEN]);
}

#[test]
fn sp0_is_sixteen_byte_aligned() {
    let (_, _, sp0) = build("/child", &["a", "b"], &["A=1"], &[]);
    assert_eq!(sp0 % 16, 0);
}

#[test]
fn all_pointers_are_inside_the_stack_mapping() {
    let (buffer, _, sp0) = build("/child", &["a", "bc"], &["A=1"], &[(6, 4096)]);
    let argc = word(&buffer, sp0) as u64;
    for index in 0..argc {
        let pointer = word(&buffer, sp0 + WORD as u64 * (index + 1));
        assert!(pointer as u64 >= base() && (pointer as u64) < TEST_TOP);
    }
    let env0 = sp0 + WORD as u64 * (1 + argc + 1);
    let pointer = word(&buffer, env0);
    assert!(pointer as u64 >= base() && (pointer as u64) < TEST_TOP);
}

#[test]
fn strings_are_in_argument_order() {
    let (buffer, _, sp0) = build("/child", &["first", "second", "third"], &[], &[]);
    let first = word(&buffer, sp0 + WORD as u64);
    let second = word(&buffer, sp0 + 2 * WORD as u64);
    let third = word(&buffer, sp0 + 3 * WORD as u64);
    assert!(first < second && second < third);
    assert_eq!(bytes_at(&buffer, first), b"first");
    assert_eq!(bytes_at(&buffer, second), b"second");
    assert_eq!(bytes_at(&buffer, third), b"third");
}

#[test]
fn environment_strings_follow_argument_strings() {
    let (buffer, _, sp0) = build("/child", &["arg"], &["ENV=1"], &[]);
    let arg = word(&buffer, sp0 + WORD as u64);
    let env0 = sp0 + WORD as u64 * 3;
    let env = word(&buffer, env0);
    assert!(arg < env);
    assert_eq!(bytes_at(&buffer, env), b"ENV=1");
}

#[test]
fn overlong_strings_are_too_large() {
    let long = "x".repeat(TEST_BUFFER + 1);
    let mut buffer = vec![0u8; TEST_BUFFER];
    assert!(matches!(
        build_stack(
            &mut buffer,
            TEST_TOP,
            "/child",
            &[&long],
            &[],
            b"/",
            &[],
            &[0; 16],
            "x86_64"
        ),
        Err(SpawnError::TooLarge)
    ));
}

#[test]
fn too_many_arguments_are_too_large() {
    let names: Vec<&str> = vec![""; 9000];
    let mut buffer = vec![0u8; TEST_BUFFER];
    assert!(matches!(
        build_stack(
            &mut buffer,
            TEST_TOP,
            "/child",
            &names,
            &[],
            b"/",
            &[],
            &[0; 16],
            "x86_64"
        ),
        Err(SpawnError::TooLarge)
    ));
}

#[test]
fn misaligned_stack_top_is_rejected() {
    let mut buffer = vec![0u8; TEST_BUFFER];
    assert!(matches!(
        build_stack(
            &mut buffer,
            TEST_TOP + 1,
            "/child",
            &[],
            &[],
            b"/",
            &[],
            &[0; 16],
            "x86_64"
        ),
        Err(SpawnError::TooLarge)
    ));
}

#[test]
fn small_buffer_is_rejected() {
    let mut buffer = [0u8; 64];
    assert!(matches!(
        build_stack(
            &mut buffer,
            TEST_TOP,
            "/child",
            &["a"],
            &[],
            b"/",
            &[],
            &[0; 16],
            "x86_64"
        ),
        Err(SpawnError::TooLarge)
    ));
}

#[test]
fn image_only_touches_the_top_of_the_buffer() {
    let mut buffer = vec![0xFFu8; TEST_BUFFER];
    let (offset, _) = build_stack(
        &mut buffer,
        TEST_TOP,
        "/child",
        &["a"],
        &[],
        b"/",
        &[],
        &[0; 16],
        "x86_64",
    )
    .unwrap();
    assert_eq!(&buffer[..offset], vec![0xFFu8; offset]);
    assert!(buffer[offset..].iter().any(|&byte| byte != 0xFF));
}

#[test]
fn no_environment_has_one_null_word() {
    let (buffer, _, sp0) = build("/child", &["/child"], &[], &[]);
    let argc = word(&buffer, sp0) as u64;
    let env0 = sp0 + WORD as u64 * (1 + argc + 1);
    assert_eq!(word(&buffer, env0), 0);
}

#[test]
fn auxv_without_random_keeps_the_value() {
    let (buffer, _, sp0) = build("/child", &["/child"], &[], &[(6, 4096)]);
    let argc = word(&buffer, sp0) as u64;
    let argv_null = sp0 + WORD as u64 * (1 + argc);
    let auxv0 = argv_null + 2 * WORD as u64;
    assert_eq!(word(&buffer, auxv0), 6);
    assert_eq!(word(&buffer, auxv0 + WORD as u64), 4096);
}

#[test]
fn same_inputs_produce_the_same_image() {
    let first = build("/child", &["a", "b"], &["A=1"], &[(6, 4096)]);
    let second = build("/child", &["a", "b"], &["A=1"], &[(6, 4096)]);
    assert_eq!(first.1, second.1);
    assert_eq!(first.2, second.2);
    assert_eq!(first.0, second.0);
}

const CHILD: Handle = Handle(0x10);
const MEMOBJ: Handle = Handle(0x20);
const THREAD: Handle = Handle(0x30);
const FILE: Handle = Handle(0x40);
const SCRATCH: usize = 0x7000_0000;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Call {
    ProcCreate,
    MemobjCreate(usize),
    Map {
        proc: u32,
        memobj: u32,
        offset: usize,
        addr: usize,
        len: usize,
        flags: usize,
    },
    Unmap {
        proc: u32,
        addr: usize,
        len: usize,
    },
    Protect {
        proc: u32,
        addr: usize,
        len: usize,
        protection: u8,
    },
    ThreadCreate {
        proc: u32,
        entry: usize,
        stack_top: usize,
        arg: usize,
    },
    ExecCred {
        proc: u32,
        file: u32,
        nosuid: bool,
        image: u32,
        interp: u32,
    },
    HandleTransfer {
        dest: u32,
        source: u32,
    },
    HandleClose(u32),
    WriteParentMem {
        addr: usize,
        len: usize,
    },
    CopyMapping {
        destination: usize,
        source: usize,
        len: usize,
    },
}

#[derive(Default)]
struct Mock {
    calls: RefCell<Vec<Call>>,
    command_at_first_thread: Option<std::string::String>,
    command: Option<std::string::String>,
    fail_proc: bool,
    fail_memobj: bool,
    fail_map: Option<usize>,
    fail_unmap: bool,
    fail_close: Option<u32>,
    fail_thread: bool,
    fail_exec: bool,
    fail_entropy: bool,
    vary_entropy: bool,
    entropy: RefCell<u8>,
    maps: usize,
    image: RefCell<Vec<u8>>,
    child_stack: RefCell<Vec<u8>>,
    /// Return a real writable buffer for `SELF_PROC` scratch maps so a direct reader has memory
    /// to fill. The default returns the fixed [`SCRATCH`] sentinel the call-sequence tests assert.
    real_self_map: bool,
    scratch: RefCell<Vec<u8>>,
}

impl Mock {
    fn calls(&self) -> Vec<Call> {
        self.calls.borrow().clone()
    }

    fn push(&self, call: Call) {
        self.calls.borrow_mut().push(call);
    }

    fn map_failure(&mut self) -> bool {
        self.maps += 1;
        self.fail_map == Some(self.maps)
    }

    fn child_stack(&self) -> Vec<u8> {
        self.child_stack.borrow().clone()
    }
}

impl Sys for Mock {
    fn load_file(&mut self, child: Handle, file: Handle, nosuid: bool) -> Result<[u64; 7], Errno> {
        assert_eq!((child, file, nosuid), (CHILD, Handle(77), false));
        if self.fail_exec {
            return Err(Errno::ESTALE);
        }
        Ok([0x9000, 0x401000, 0x400040, 4, 0x8000, 0x18000, 1])
    }

    fn proc_create(&mut self) -> Result<Handle, Errno> {
        self.push(Call::ProcCreate);
        if self.fail_proc {
            Err(Errno::EIO)
        } else {
            Ok(CHILD)
        }
    }

    fn set_command(&mut self, proc: Handle, command: &str) -> Result<(), Errno> {
        assert_eq!(proc, CHILD);
        self.command = Some(command.into());
        Ok(())
    }

    fn memobj_create(&mut self, len: usize) -> Result<Handle, Errno> {
        self.push(Call::MemobjCreate(len));
        if self.fail_memobj {
            Err(Errno::EIO)
        } else {
            Ok(MEMOBJ)
        }
    }

    fn map(
        &mut self,
        proc: Handle,
        memobj: Handle,
        offset: usize,
        addr: usize,
        len: usize,
        flags: usize,
    ) -> Result<usize, Errno> {
        self.push(Call::Map {
            proc: proc.0,
            memobj: memobj.0,
            offset,
            addr,
            len,
            flags,
        });
        if self.map_failure() {
            return Err(Errno::EIO);
        }
        // Model the contract's visibility: the child's stack mapping sees the
        // parent's filled pages at map time.  A private COW mapping is a
        // snapshot of the object's present pages; a shared mapping would keep
        // following later parent writes.  The test below asserts the snapshot.
        if proc == CHILD && memobj == MEMOBJ && len == STACK_SIZE {
            *self.child_stack.borrow_mut() = self.image.borrow().clone();
        }
        if proc == Handle::SELF_PROC && addr == 0 {
            if self.real_self_map {
                let mut scratch = self.scratch.borrow_mut();
                scratch.resize(len, 0);
                Ok(scratch.as_mut_ptr() as usize)
            } else {
                Ok(SCRATCH)
            }
        } else {
            Ok(addr)
        }
    }

    fn unmap(&mut self, proc: Handle, addr: usize, len: usize) -> Result<(), Errno> {
        self.push(Call::Unmap {
            proc: proc.0,
            addr,
            len,
        });
        if self.fail_unmap {
            Err(Errno::EIO)
        } else {
            Ok(())
        }
    }

    fn protect(
        &mut self,
        proc: Handle,
        addr: usize,
        len: usize,
        protection: u8,
    ) -> Result<(), Errno> {
        self.push(Call::Protect {
            proc: proc.0,
            addr,
            len,
            protection,
        });
        Ok(())
    }

    fn thread_create(
        &mut self,
        proc: Handle,
        entry: usize,
        stack_top: usize,
        arg: usize,
    ) -> Result<Handle, Errno> {
        self.command_at_first_thread.clone_from(&self.command);
        self.push(Call::ThreadCreate {
            proc: proc.0,
            entry,
            stack_top,
            arg,
        });
        if self.fail_thread {
            Err(Errno::EIO)
        } else {
            Ok(THREAD)
        }
    }

    fn exec_cred(
        &mut self,
        proc: Handle,
        file: Handle,
        nosuid: bool,
        image: Handle,
        interp: Handle,
    ) -> Result<(), Errno> {
        self.push(Call::ExecCred {
            proc: proc.0,
            file: file.0,
            nosuid,
            image: image.0,
            interp: interp.0,
        });
        if self.fail_exec {
            Err(Errno::EIO)
        } else {
            Ok(())
        }
    }

    fn handle_close(&mut self, handle: Handle) -> Result<(), Errno> {
        self.push(Call::HandleClose(handle.0));
        if self.fail_close == Some(handle.0) {
            Err(Errno::EIO)
        } else {
            Ok(())
        }
    }

    fn handle_transfer(&mut self, dest: Handle, source: Handle) -> Result<Handle, Errno> {
        self.push(Call::HandleTransfer {
            dest: dest.0,
            source: source.0,
        });
        Ok(Handle(source.0.saturating_add(0x1000)))
    }

    fn write_parent_mem(&mut self, addr: usize, bytes: &[u8]) {
        self.push(Call::WriteParentMem {
            addr,
            len: bytes.len(),
        });
        *self.image.borrow_mut() = bytes.to_vec();
    }

    fn copy_mapping(&mut self, destination: usize, source: usize, len: usize) {
        self.push(Call::CopyMapping {
            destination,
            source,
            len,
        });
    }

    fn random_fill(&mut self, out: &mut [u8]) -> Result<(), Errno> {
        if self.fail_entropy {
            return Err(Errno::EAGAIN);
        }
        if self.vary_entropy {
            let value = *self.entropy.borrow();
            out.fill(value);
            *self.entropy.borrow_mut() = value.wrapping_add(1);
        } else {
            out.fill(0);
            if let Some(last) = out.last_mut() {
                *last = 1;
            }
        }
        Ok(())
    }
}

#[test]
fn held_spawn_uses_kernel_entry_and_only_stages_the_stack() {
    let mut sys = Mock::default();
    let options = SpawnOptions {
        args: &["prog"],
        env: &[],
    };
    let result =
        spawn_open_image_with(Handle(77), "/prog", &options, b"/dir", &[], false, &mut sys);
    assert_eq!(result, Ok(CHILD));
    let calls = sys.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|c| matches!(c, Call::MemobjCreate(_)))
            .count(),
        1
    );
    assert!(calls.contains(&Call::MemobjCreate(STACK_SIZE)));
    assert!(
        calls
            .iter()
            .any(|c| matches!(c, Call::ThreadCreate { entry: 0x9000, .. }))
    );
    let stack = sys.child_stack();
    for (key, value) in [
        (AT_ENTRY, 0x401000usize),
        (AT_PHDR, 0x400040),
        (AT_BASE, 0x8000),
        (AT_RAVEN_LIBC, 0x18000),
        (AT_SECURE, 1),
    ] {
        let pair = [key.to_ne_bytes(), value.to_ne_bytes()].concat();
        assert!(stack.windows(pair.len()).any(|w| w == pair));
    }
}

#[test]
fn held_spawn_rejects_stale_load_without_a_copy_retry() {
    let mut sys = Mock {
        fail_exec: true,
        ..Mock::default()
    };
    let options = SpawnOptions {
        args: &[],
        env: &[],
    };
    let result = spawn_open_image_with(Handle(77), "/prog", &options, b"/", &[], false, &mut sys);
    assert_eq!(result, Err(SpawnError::Sys(Errno::ESTALE)));
    assert_eq!(sys.calls(), [Call::ProcCreate, Call::HandleClose(CHILD.0)]);
}

#[test]
fn shared_loader_names_the_child_before_it_runs() {
    let elf = child_elf(false, false);
    let long = "界".repeat(90);
    for (argv, expected) in [
        (&[][..], "/usr/libexec/consd"),
        (&[""][..], "/usr/libexec/consd"),
        (&["consd", "--flag"][..], "consd"),
        (&[long.as_str()][..], &long[..255]),
    ] {
        let mut mock = Mock::default();
        spawn_image_with(&elf, "/usr/libexec/consd", &options(argv, &[]), &mut mock).unwrap();
        assert_eq!(mock.command_at_first_thread.as_deref(), Some(expected));
    }
}

fn child_elf(interp: bool, partial_page: bool) -> Vec<u8> {
    const PAGE: usize = 4096;
    const SEGMENT: u64 = 0x0040_0000;
    let mut elf = vec![0u8; PAGE];
    elf[0..4].copy_from_slice(b"\x7fELF");
    elf[4] = 2;
    elf[5] = 1;
    elf[6] = 1;
    put_u16(&mut elf, 16, 2);
    put_u16(&mut elf, 18, 62);
    put_u32(&mut elf, 20, 1);
    put_u64(&mut elf, 24, SEGMENT + 0x100);
    put_u64(&mut elf, 32, 64);
    put_u16(&mut elf, 52, 64);
    put_u16(&mut elf, 54, 56);
    put_u16(&mut elf, 56, if interp { 2 } else { 1 });

    put_u32(&mut elf, 64, 1);
    put_u32(&mut elf, 68, 5);
    put_u64(&mut elf, 72, 0);
    put_u64(&mut elf, 80, SEGMENT);
    put_u64(&mut elf, 88, 0);
    put_u64(&mut elf, 96, if partial_page { 0x800 } else { 0x1000 });
    put_u64(&mut elf, 104, 0x1000);
    put_u64(&mut elf, 112, 0x1000);

    if interp {
        put_u32(&mut elf, 120, 3);
        put_u32(&mut elf, 124, 4);
        put_u64(&mut elf, 128, 0x200);
        put_u64(&mut elf, 136, 0);
        put_u64(&mut elf, 144, 0);
        put_u64(&mut elf, 152, 15);
        put_u64(&mut elf, 160, 15);
        put_u64(&mut elf, 168, 1);
        elf[0x200..0x20f].copy_from_slice(b"/usr/lib/ld.so\0");
    }

    elf[0x100..0x10b].copy_from_slice(&[
        0xb8, 0x01, 0x00, 0x00, 0x00, 0x31, 0xff, 0x0f, 0x05, 0x0f, 0x0b,
    ]);
    elf
}

fn initfs_with(elf: &[u8]) -> Vec<u8> {
    const IMAGE: usize = 8192;
    let mut image = vec![0u8; IMAGE];
    image[0..8].copy_from_slice(b"RAVENFS1");
    put_u32(&mut image, 8, 1);
    put_u32(&mut image, 12, 64);
    put_u32(&mut image, 16, 1);
    put_u32(&mut image, 20, 48);
    put_u64(&mut image, 24, 112);
    put_u64(&mut image, 32, 6);
    put_u64(&mut image, 40, IMAGE as u64);
    put_u32(&mut image, 64, 0);
    put_u32(&mut image, 68, 6);
    put_u64(&mut image, 72, 4096);
    put_u64(&mut image, 80, 4096);
    put_u32(&mut image, 88, 0o755);
    put_u32(&mut image, 92, raven_initfs::crc32(elf));
    image[112..118].copy_from_slice(b"/child");
    image[4096..8192].copy_from_slice(elf);
    image
}

fn valid_initfs() -> Vec<u8> {
    initfs_with(&child_elf(false, false))
}

fn put_u16(data: &mut [u8], offset: usize, value: u16) {
    data[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(data: &mut [u8], offset: usize, value: u32) {
    data[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(data: &mut [u8], offset: usize, value: u64) {
    data[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn options<'a>(args: &'a [&'a str], env: &'a [&'a str]) -> SpawnOptions<'a> {
    SpawnOptions { args, env }
}

fn run(mock: &mut Mock) -> Result<Handle, SpawnError> {
    let image = valid_initfs();
    let initfs = Initfs::parse(&image).unwrap();
    spawn_with(&initfs, "/child", &options(&["/child", "world"], &[]), mock)
}

#[test]
fn success_call_sequence() {
    let image = valid_initfs();
    let initfs = Initfs::parse(&image).unwrap();
    let data_offset = initfs.get("/child").unwrap().data_offset as usize;
    let mut mock = Mock::default();
    let child = spawn_with(
        &initfs,
        "/child",
        &options(&["/child", "world"], &["A=B"]),
        &mut mock,
    )
    .unwrap();
    assert_eq!(child, CHILD);
    let calls = mock.calls();
    assert_eq!(calls.len(), 10, "{calls:?}");
    assert_eq!(calls[0], Call::ProcCreate);
    assert_eq!(
        calls[1],
        Call::Map {
            proc: CHILD.0,
            memobj: Handle::INITFS.0,
            offset: data_offset,
            addr: 0x0040_0000,
            len: 0x1000,
            flags: prot::READ | prot::EXEC,
        }
    );
    assert_eq!(calls[2], Call::MemobjCreate(STACK_SIZE));
    assert_eq!(
        calls[3],
        Call::Map {
            proc: Handle::SELF_PROC.0,
            memobj: MEMOBJ.0,
            offset: 0,
            addr: 0,
            len: STACK_SIZE,
            flags: map::pack(prot::READ | prot::WRITE, map::SHARED),
        }
    );
    assert!(matches!(&calls[4], Call::WriteParentMem { len, .. } if *len > 0));
    let (stack_base, flags) = match &calls[5] {
        Call::Map { addr, flags, .. } => (*addr, *flags),
        other => panic!("expected child stack map, got {other:?}"),
    };
    assert_eq!(stack_base, usize::try_from(USER_END).unwrap() - STACK_SIZE);
    // K196: the child stack is private so PROC_FORK can copy-on-write it.
    assert_eq!(flags, map::pack(prot::READ | prot::WRITE, map::FIXED));
    assert_eq!(
        calls[6],
        Call::Unmap {
            proc: Handle::SELF_PROC.0,
            addr: SCRATCH,
            len: STACK_SIZE,
        }
    );
    assert_eq!(calls[7], Call::HandleClose(MEMOBJ.0));
    assert!(matches!(
        &calls[8],
        Call::ThreadCreate {
            proc,
            entry: 0x0040_0100,
            stack_top,
            arg
        } if *proc == CHILD.0 && stack_top == arg && *stack_top >= stack_base
    ));
    assert_eq!(calls[9], Call::HandleClose(THREAD.0));
}

#[test]
fn contract_c13_stack_sequence_and_visibility() {
    let image = valid_initfs();
    let initfs = Initfs::parse(&image).unwrap();
    let mut mock = Mock::default();
    spawn_with(
        &initfs,
        "/child",
        &options(&["/child", "world"], &[]),
        &mut mock,
    )
    .unwrap();
    let calls = mock.calls();

    let memobj_at = calls
        .iter()
        .position(|call| matches!(call, Call::MemobjCreate(len) if *len == STACK_SIZE))
        .expect("stack MEMOBJ_CREATE");
    let scratch = calls
        .iter()
        .enumerate()
        .skip(memobj_at)
        .find_map(|(index, call)| match call {
            Call::Map {
                proc,
                memobj,
                flags,
                ..
            } if *proc == Handle::SELF_PROC.0 && *memobj == MEMOBJ.0 => Some((index, *flags)),
            _ => None,
        })
        .expect("parent stack MAP");
    let fill_at = calls
        .iter()
        .enumerate()
        .skip(scratch.0 + 1)
        .find_map(|(index, call)| matches!(call, Call::WriteParentMem { .. }).then_some(index))
        .expect("stack fill");
    let child = calls
        .iter()
        .enumerate()
        .skip(fill_at + 1)
        .find_map(|(index, call)| match call {
            Call::Map {
                proc,
                memobj,
                flags,
                ..
            } if *proc == CHILD.0 && *memobj == MEMOBJ.0 => Some((index, *flags)),
            _ => None,
        })
        .expect("child stack MAP");

    assert!(memobj_at < scratch.0);
    assert!(scratch.0 < fill_at);
    assert!(fill_at < child.0);
    assert_eq!(scratch.1, map::pack(prot::READ | prot::WRITE, map::SHARED));
    // C13 correction (donor tie-break): the parent scratch is SHARED so it can
    // populate the object, but the child stack is private COW.  NetBSD
    // uvm_mmap.c:1057 `uvm_mmap_anon` uses MAP_PRIVATE|MAP_ANON; uvm_map.c:4626
    // `uvmspace_fork` shares only MAP_INHERIT_SHARE entries and copies the
    // private ones.  Illumos vm_as.c:1626 maps AS_MAP_STACK under MAP_PRIVATE.
    // A shared stack would be visible across fork and let a child scribble on
    // the parent's frames.
    assert_eq!(child.1, map::pack(prot::READ | prot::WRITE, map::FIXED));
    // Map flags live at `map::SHIFT`; the unpacked `prot|SHARED` form is not used.
    assert_ne!(scratch.1, prot::READ | prot::WRITE | map::SHARED);
    assert_ne!(scratch.1 & (map::SHARED << map::SHIFT), 0);
    assert_eq!(child.1 & (map::SHARED << map::SHIFT), 0);

    // The child sees the parent's filled stack at map time.
    let snapshot = mock.child_stack();
    assert!(snapshot.windows(6).any(|window| window == b"/child"));
    assert!(snapshot.windows(5).any(|window| window == b"world"));
    // A private COW mapping would not see a later parent write.
    mock.write_parent_mem(SCRATCH, b"LATE-WRITE");
    assert!(
        !mock
            .child_stack()
            .windows(10)
            .any(|window| window == b"LATE-WRITE")
    );
}

#[test]
fn an_image_open_requests_the_read_wire_bit() {
    let flags = image_open_flags().expect("image open flags");
    assert_eq!(
        flags.to_wire(),
        1,
        "raw O_RDONLY=0 is not a valid wire flag"
    );
}

#[test]
fn success_closes_the_thread_handle_and_keeps_the_child() {
    let image = valid_initfs();
    let initfs = Initfs::parse(&image).unwrap();
    let mut mock = Mock::default();
    let child = spawn_with(&initfs, "/child", &options(&[], &[]), &mut mock).unwrap();
    assert_eq!(child, CHILD);
    let calls = mock.calls();
    let closes: Vec<u32> = calls
        .iter()
        .filter_map(|call| match call {
            Call::HandleClose(handle) => Some(*handle),
            _ => None,
        })
        .collect();
    assert_eq!(closes.last(), Some(&THREAD.0));
    assert!(
        !closes.contains(&CHILD.0),
        "a successful spawn must keep the process handle: {closes:?}"
    );
}

#[test]
fn not_found_does_nothing() {
    let image = valid_initfs();
    let initfs = Initfs::parse(&image).unwrap();
    let mut mock = Mock::default();
    let error = spawn_with(&initfs, "/missing", &options(&[], &[]), &mut mock).unwrap_err();
    assert_eq!(error, SpawnError::NotFound);
    assert!(mock.calls().is_empty());
}

#[test]
fn missing_interpreter_is_reported() {
    let image = initfs_with(&child_elf(true, false));
    let initfs = Initfs::parse(&image).unwrap();
    let mut mock = Mock::default();
    let error = spawn_with(&initfs, "/child", &options(&[], &[]), &mut mock).unwrap_err();
    assert_eq!(error, SpawnError::NotFound);
    assert!(mock.calls().is_empty());
}

fn interp_elf() -> Vec<u8> {
    let mut elf = child_elf(false, false);
    put_u16(&mut elf, 16, 3);
    elf
}

/// The release `ld-elf.so.1` shape: an `ET_DYN` interpreter whose first `PT_LOAD` is at
/// `vaddr=0`. The parser must accept the raw image; `plan_biased` applies `INTERP_BASE`.
fn interp_elf_at_zero() -> Vec<u8> {
    let mut elf = child_elf(false, false);
    put_u16(&mut elf, 16, 3);
    put_u64(&mut elf, 24, 0x100);
    put_u64(&mut elf, 80, 0);
    elf
}

#[test]
fn interpreter_at_zero_parses_before_biasing() {
    let interpreter = interp_elf_at_zero();
    let raw = Elf::parse(&interpreter, target_machine(), USER_MIN..USER_END);
    match raw {
        Err(error) => assert_eq!(
            error,
            ElfError::SegmentOutsideUserRange,
            "the old parse window must reject the raw vaddr-0 interpreter"
        ),
        Ok(_) => panic!("the old parse window unexpectedly accepted vaddr=0"),
    }

    let mut mock = Mock::default();
    let (_, plan, bias) =
        plan_image(&mut mock, &interpreter, true).expect("vaddr-0 interpreter must plan");
    assert_eq!(bias, INTERP_BASE);
    let mut steps = plan;
    let first = steps
        .next()
        .expect("the interpreter has at least one load step");
    assert_eq!(
        first.vaddr, INTERP_BASE,
        "the first step is the biased base, not page 0"
    );
    assert!(first.vaddr >= USER_MIN);
    for step in steps {
        assert!(step.vaddr >= USER_MIN);
        assert!(step.vaddr.saturating_add(step.len) <= USER_END);
    }
}

fn two_file_initfs(main: &[u8], interpreter: &[u8]) -> Vec<u8> {
    let mut builder = raven_initfs::InitfsBuilder::new();
    builder.add_file("/child", main, 0o755).unwrap();
    builder.add_file("/usr/lib/ld.so", interpreter, 0o755).unwrap();
    builder.build()
}

#[test]
fn interpreter_is_mapped_and_the_thread_starts_at_its_entry() {
    let main = child_elf(true, false);
    let interpreter = interp_elf();
    let image = two_file_initfs(&main, &interpreter);
    let initfs = Initfs::parse(&image).unwrap();
    let mut mock = Mock::default();
    let child = spawn_with(&initfs, "/child", &options(&[], &[]), &mut mock).unwrap();
    assert_eq!(child, CHILD);
    let calls = mock.calls();
    let interp_base = usize::try_from(INTERP_BASE).unwrap();
    assert!(calls.iter().any(|call| matches!(
        call,
        Call::Map {
            proc,
            memobj,
            addr,
            ..
        } if *proc == CHILD.0
            && *memobj == Handle::INITFS.0
            && *addr == interp_base + 0x0040_0000
    )));
    assert!(calls.iter().any(|call| matches!(
        call,
        Call::Map {
            proc,
            memobj,
            addr,
            ..
        } if *proc == CHILD.0
            && *memobj == Handle::INITFS.0
            && *addr == 0x0040_0000
    )));
    assert!(calls.iter().any(|call| matches!(
        call,
        Call::ThreadCreate { entry, .. } if *entry == interp_base + 0x0040_0100
    )));
}

#[test]
fn initfs_subrange_spawn_maps_from_the_declared_offsets() {
    let main = child_elf(true, false);
    let interpreter = interp_elf();
    let image = two_file_initfs(&main, &interpreter);
    let initfs = Initfs::parse(&image).unwrap();
    let child_entry = initfs.get("/child").expect("/child");
    let interp_entry = initfs.get("/usr/lib/ld.so").expect("/usr/lib/ld.so");
    assert_eq!(interpreter_path(child_entry.data), Ok(Some("/usr/lib/ld.so")));

    let mut mock = Mock::default();
    let child = spawn_initfs_image_with(
        child_entry.data,
        child_entry.data_offset,
        Some((interp_entry.data, interp_entry.data_offset)),
        Some(4096),
        "/child",
        &options(&[], &[]),
        b"/",
        &[],
        &mut mock,
    )
    .unwrap();
    assert_eq!(child, CHILD);
    let interp_base = usize::try_from(INTERP_BASE).unwrap();
    let calls = mock.calls();
    assert!(calls.iter().any(|call| matches!(
        call,
        Call::Map {
            proc,
            memobj,
            addr,
            ..
        } if *proc == CHILD.0
            && *memobj == Handle::INITFS.0
            && *addr == interp_base + 0x0040_0000
    )));
    assert!(calls.iter().any(|call| matches!(
        call,
        Call::Map {
            proc,
            memobj,
            addr,
            ..
        } if *proc == CHILD.0
            && *memobj == Handle::INITFS.0
            && *addr == 0x0040_0000
    )));
}

#[test]
fn initfs_subrange_spawn_rejects_a_missing_interpreter() {
    let main = child_elf(true, false);
    let mut mock = Mock::default();
    let result = spawn_initfs_image_with(
        &main,
        0,
        None,
        None,
        "/child",
        &options(&[], &[]),
        b"/",
        &[],
        &mut mock,
    );
    assert_eq!(result.err(), Some(SpawnError::NotFound));
}

#[test]
fn initfs_copy_tail_maps_the_source_private() {
    let mut main = child_elf(true, true);
    put_u16(&mut main, 16, 3);
    let interpreter = interp_elf();
    let image = two_file_initfs(&main, &interpreter);
    let initfs = Initfs::parse(&image).unwrap();
    let mut mock = Mock::default();
    spawn_with(&initfs, "/child", &options(&[], &[]), &mut mock).unwrap();
    let calls = mock.calls();
    assert!(calls.iter().any(|call| matches!(
        call,
        Call::CopyMapping { len, .. } if *len == 0x800
    )));
    for call in &calls {
        if let Call::Map {
            proc,
            memobj,
            flags,
            ..
        } = call
            && *proc == Handle::SELF_PROC.0
            && *memobj == Handle::INITFS.0
        {
            assert_eq!(
                *flags & map::pack(0, map::SHARED),
                0,
                "initfs source map must be private: {call:?}"
            );
        }
    }
}

#[test]
fn platform_and_execfn_point_into_the_stack() {
    let (buffer, _, sp0) = build(
        "/child",
        &["/child"],
        &[],
        &[(AT_PLATFORM, 0), (AT_EXECFN, 0)],
    );
    let argc = word(&buffer, sp0) as u64;
    let argv_null = sp0 + WORD as u64 * (1 + argc);
    let auxv0 = argv_null + 2 * WORD as u64;
    assert_eq!(word(&buffer, auxv0), AT_PLATFORM);
    let platform = word(&buffer, auxv0 + WORD as u64);
    assert_eq!(bytes_at(&buffer, platform), b"x86_64");
    assert_eq!(word(&buffer, auxv0 + 2 * WORD as u64), AT_EXECFN);
    let execfn = word(&buffer, auxv0 + 3 * WORD as u64);
    assert_eq!(bytes_at(&buffer, execfn), b"/child");
}

#[test]
fn execfn_uses_the_resolved_path_not_argv_zero() {
    let (buffer, _, sp0) = build(
        "/usr/bin/tool",
        &["tool"],
        &[],
        &[(AT_PLATFORM, 0), (AT_EXECFN, 0)],
    );
    let argc = word(&buffer, sp0) as u64;
    let argv_null = sp0 + WORD as u64 * (1 + argc);
    let auxv0 = argv_null + 2 * WORD as u64;
    assert_eq!(word(&buffer, auxv0 + 2 * WORD as u64), AT_EXECFN);
    let execfn = word(&buffer, auxv0 + 3 * WORD as u64);
    assert_eq!(bytes_at(&buffer, execfn), b"/usr/bin/tool");
}

#[test]
fn a_dynamic_partial_page_uses_copy_tail() {
    let mut main = child_elf(true, true);
    put_u16(&mut main, 16, 3);
    let interpreter = interp_elf();
    let mut mock = Mock::default();
    spawn_image_with_interp(
        &main,
        Some(&interpreter),
        "/child",
        &options(&[], &[]),
        &mut mock,
    )
    .unwrap();
    let calls = mock.calls();
    assert!(calls.contains(&Call::MemobjCreate(4096)));
    assert!(calls.iter().any(|call| matches!(
        call,
        Call::CopyMapping { len, .. } if *len == 0x800
    )));
    assert!(calls.iter().any(|call| matches!(
        call,
        Call::Protect {
            proc,
            addr,
            protection,
            ..
        } if *proc == CHILD.0 && *addr == usize::try_from(MAIN_PIE_BASE).unwrap() + 0x0040_0000 && usize::from(*protection) == prot::READ | prot::EXEC
    )));
}

#[test]
fn auxv_has_the_pg50_keys_and_at_base() {
    let interpreter = interp_elf();
    let main = child_elf(true, false);
    let main_elf = Elf::parse(&main, target_machine(), USER_MIN..USER_END).unwrap();
    let (auxv, len) = build_auxv(&main_elf, 0, INTERP_BASE, None, None, TEST_ID, true);
    let pairs = &auxv[..len];
    let has = |key: usize, value: Option<usize>| {
        pairs
            .iter()
            .any(|(k, v)| *k == key && value.is_none_or(|want| *v == want))
    };
    assert!(has(AT_BASE, Some(usize::try_from(INTERP_BASE).unwrap())));
    assert!(has(AT_PHENT, Some(PHENT)));
    assert!(has(AT_PHNUM, None));
    assert!(has(AT_ENTRY, Some(0x0040_0100)));
    assert!(has(AT_PLATFORM, Some(0)));
    assert!(has(AT_EXECFN, Some(0)));
    assert!(has(AT_MINSIGSTKSZ, Some(8192)));
    assert!(has(AT_UID, Some(1000)));
    assert!(has(AT_EUID, Some(0)));
    assert!(has(AT_GID, Some(1000)));
    assert!(has(AT_EGID, Some(0)));
    assert!(has(AT_SECURE, Some(1)));
    let interp_elf = Elf::parse(&interpreter, target_machine(), USER_MIN..USER_END).unwrap();
    assert_eq!(main_elf.interp(), Some("/usr/lib/ld.so"));
    assert_eq!(interp_elf.interp(), None);
}

#[test]
fn no_alloc_fdmap_rejects_inherited_descriptors() {
    assert_eq!(no_alloc_fdmap(&[]), Ok(()));
    assert_eq!(
        no_alloc_fdmap(&[SpawnFd {
            fd: 1,
            handle: 7,
            kind: 4,
            status: 2,
            event: 0,
        }]),
        Err(SpawnError::Sys(Errno::ENOTSUP))
    );
}

#[test]
fn fdmap_auxv_and_the_rfdm_block_are_encoded() {
    let main = child_elf(false, false);
    let elf = Elf::parse(&main, target_machine(), USER_MIN..USER_END).unwrap();
    let (auxv, len) = build_auxv(&elf, 0, 0, None, Some((0x7fff_0000, 2)), TEST_ID, false);
    let pairs = &auxv[..len];
    let has = |key: usize, value: usize| pairs.iter().any(|(k, v)| *k == key && *v == value);
    assert!(has(0x7003, 0x7fff_0000));
    assert!(has(0x7004, 2));
    assert!(has(0x7006, raven_abi::ABI_VERSION as usize));

    let block = encode_fdmap(&[
        SpawnFd {
            fd: 1,
            handle: 7,
            kind: 4,
            status: 0,
            event: 9,
        },
        SpawnFd {
            fd: 2,
            handle: 8,
            kind: 2,
            status: 2,
            event: 0,
        },
    ])
    .unwrap();
    // Version 5, two 53-byte entries, no string table.
    assert_eq!(block.get(..4), Some(b"RFDM".as_slice()));
    assert_eq!(block.get(4..6), Some(5u16.to_le_bytes().as_slice()));
    assert_eq!(block.get(6..8), Some(2u16.to_le_bytes().as_slice()));
    assert_eq!(block.len(), 8 + 2 * 53);
    // Entry 1: fd 1, handle 7, kind Pipe (4), blocking status, NO_PATH, event 9.
    assert_eq!(block.get(8..12), Some(1i32.to_le_bytes().as_slice()));
    assert_eq!(block.get(12..16), Some(7u32.to_le_bytes().as_slice()));
    assert_eq!(block.get(16), Some(&4u8));
    assert_eq!(block.get(18..22), Some(0u32.to_le_bytes().as_slice()));
    assert_eq!(block.get(22..26), Some(u32::MAX.to_le_bytes().as_slice()));
    assert_eq!(block.get(26..30), Some(9u32.to_le_bytes().as_slice()));
    // Entry 2 starts at 8 + 53: handle 8, kind Tty (2), event 0.
    assert_eq!(block.get(61..65), Some(2i32.to_le_bytes().as_slice()));
    assert_eq!(block.get(65..69), Some(8u32.to_le_bytes().as_slice()));
    assert_eq!(block.get(69), Some(&2u8));
    assert_eq!(block.get(79..83), Some(0u32.to_le_bytes().as_slice()));
}

#[test]
fn fdmap_transfers_the_data_and_event_handles() {
    let elf = child_elf(false, true);
    let mut mock = Mock::default();
    let fds = [SpawnFd {
        fd: 0,
        handle: 7,
        kind: 4,
        status: 0,
        event: 9,
    }];
    let child =
        spawn_image_with_fdmap(&elf, "/child", &options(&[], &[]), &fds, &mut mock).unwrap();
    assert_eq!(child, CHILD);
    let calls = mock.calls();
    assert!(calls.contains(&Call::HandleTransfer {
        dest: CHILD.0,
        source: 7,
    }));
    assert!(calls.contains(&Call::HandleTransfer {
        dest: CHILD.0,
        source: 9,
    }));
    assert!(calls.contains(&Call::MemobjCreate(4096)));
}

#[test]
fn copy_tail_is_planned_for_non_page_aligned_initfs() {
    let image = initfs_with(&child_elf(false, true));
    let initfs = Initfs::parse(&image).unwrap();
    let mut mock = Mock::default();
    let child = spawn_with(&initfs, "/child", &options(&[], &[]), &mut mock).unwrap();
    assert_eq!(child, CHILD);
    // The partial file page is copied through a scratch memory object, exactly as the kernel
    // `Copy` rule does for a file-backed ET_EXEC.
    assert!(
        mock.calls()
            .iter()
            .any(|call| matches!(call, Call::MemobjCreate(_)))
    );
}

#[test]
fn proc_create_failure_has_nothing_to_clean() {
    let mut mock = Mock {
        fail_proc: true,
        ..Mock::default()
    };
    let error = run(&mut mock).unwrap_err();
    assert_eq!(error, SpawnError::Sys(Errno::EIO));
    assert_eq!(mock.calls(), vec![Call::ProcCreate]);
}

#[test]
fn segment_map_failure_closes_the_child() {
    let mut mock = Mock {
        fail_map: Some(1),
        ..Mock::default()
    };
    let error = run(&mut mock).unwrap_err();
    assert_eq!(error, SpawnError::Sys(Errno::EIO));
    assert_eq!(mock.calls().last(), Some(&Call::HandleClose(CHILD.0)));
    assert!(!mock.calls().contains(&Call::MemobjCreate(STACK_SIZE)));
}

#[test]
fn memobj_failure_closes_the_child() {
    let mut mock = Mock {
        fail_memobj: true,
        ..Mock::default()
    };
    let error = run(&mut mock).unwrap_err();
    assert_eq!(error, SpawnError::Sys(Errno::EIO));
    assert_eq!(mock.calls().last(), Some(&Call::HandleClose(CHILD.0)));
}

#[test]
fn scratch_map_failure_closes_memobj_and_child() {
    let mut mock = Mock {
        fail_map: Some(2),
        ..Mock::default()
    };
    let error = run(&mut mock).unwrap_err();
    assert_eq!(error, SpawnError::Sys(Errno::EIO));
    let calls = mock.calls();
    assert!(calls.contains(&Call::HandleClose(MEMOBJ.0)));
    assert_eq!(calls.last(), Some(&Call::HandleClose(CHILD.0)));
}

#[test]
fn child_stack_map_failure_unmaps_and_closes() {
    let mut mock = Mock {
        fail_map: Some(3),
        ..Mock::default()
    };
    let error = run(&mut mock).unwrap_err();
    assert_eq!(error, SpawnError::Sys(Errno::EIO));
    let calls = mock.calls();
    assert!(calls.contains(&Call::Unmap {
        proc: Handle::SELF_PROC.0,
        addr: SCRATCH,
        len: STACK_SIZE,
    }));
    assert!(calls.contains(&Call::HandleClose(MEMOBJ.0)));
    assert_eq!(calls.last(), Some(&Call::HandleClose(CHILD.0)));
}

#[test]
fn unmap_failure_closes_memobj_and_child() {
    let mut mock = Mock {
        fail_unmap: true,
        ..Mock::default()
    };
    let error = run(&mut mock).unwrap_err();
    assert_eq!(error, SpawnError::Sys(Errno::EIO));
    let calls = mock.calls();
    assert!(calls.contains(&Call::HandleClose(MEMOBJ.0)));
    assert_eq!(calls.last(), Some(&Call::HandleClose(CHILD.0)));
}

#[test]
fn memobj_close_failure_closes_the_child() {
    let mut mock = Mock {
        fail_close: Some(MEMOBJ.0),
        ..Mock::default()
    };
    let error = run(&mut mock).unwrap_err();
    assert_eq!(error, SpawnError::Sys(Errno::EIO));
    assert_eq!(mock.calls().last(), Some(&Call::HandleClose(CHILD.0)));
}

#[test]
fn thread_create_failure_closes_the_child() {
    let mut mock = Mock {
        fail_thread: true,
        ..Mock::default()
    };
    let error = run(&mut mock).unwrap_err();
    assert_eq!(error, SpawnError::Sys(Errno::EIO));
    assert_eq!(mock.calls().last(), Some(&Call::HandleClose(CHILD.0)));
}

#[test]
fn oversized_stack_image_cleans_up() {
    let long = "x".repeat(STACK_SIZE + 1);
    let image = valid_initfs();
    let initfs = Initfs::parse(&image).unwrap();
    let mut mock = Mock::default();
    let error = spawn_with(&initfs, "/child", &options(&[&long], &[]), &mut mock).unwrap_err();
    assert_eq!(error, SpawnError::TooLarge);
    let calls = mock.calls();
    assert!(calls.contains(&Call::Unmap {
        proc: Handle::SELF_PROC.0,
        addr: SCRATCH,
        len: STACK_SIZE,
    }));
    assert!(calls.contains(&Call::HandleClose(MEMOBJ.0)));
    assert_eq!(calls.last(), Some(&Call::HandleClose(CHILD.0)));
    assert!(
        !calls
            .iter()
            .any(|call| matches!(call, Call::ThreadCreate { .. }))
    );
}

#[test]
fn parent_memory_contains_the_c8_stack() {
    let mut mock = Mock::default();
    run(&mut mock).unwrap();
    let image = mock.image.borrow();
    assert!(!image.is_empty());
    assert!(image.len() <= STACK_SIZE);
}

#[test]
fn image_spawn_copies_the_elf_and_protects_text() {
    let elf = child_elf(false, false);
    let mut mock = Mock::default();
    let child = spawn_image_with(
        &elf,
        "/child",
        &options(&["/child", "world"], &[]),
        &mut mock,
    )
    .unwrap();
    assert_eq!(child, CHILD);
    let calls = mock.calls();
    assert_eq!(calls[0], Call::MemobjCreate(4096));
    assert_eq!(
        calls[1],
        Call::Map {
            proc: Handle::SELF_PROC.0,
            memobj: MEMOBJ.0,
            offset: 0,
            addr: 0,
            len: 4096,
            flags: map::pack(prot::READ | prot::WRITE, map::SHARED),
        }
    );
    assert_eq!(
        calls[2],
        Call::WriteParentMem {
            addr: SCRATCH,
            len: 4096,
        }
    );
    assert_eq!(
        calls[3],
        Call::Unmap {
            proc: Handle::SELF_PROC.0,
            addr: SCRATCH,
            len: 4096,
        }
    );
    assert_eq!(calls[4], Call::ProcCreate);
    assert_eq!(
        calls[5],
        Call::Map {
            proc: CHILD.0,
            memobj: MEMOBJ.0,
            offset: 0,
            addr: 0x0040_0000,
            len: 0x1000,
            flags: prot::READ | prot::WRITE,
        }
    );
    assert_eq!(
        calls[6],
        Call::Protect {
            proc: CHILD.0,
            addr: 0x0040_0000,
            len: 0x1000,
            protection: (prot::READ | prot::EXEC) as u8,
        }
    );
    assert_eq!(calls[7], Call::HandleClose(MEMOBJ.0));
    assert!(matches!(&calls[8], Call::MemobjCreate(STACK_SIZE)));
}

#[test]
fn image_spawn_rejects_an_oversized_image() {
    let image = vec![0u8; MAX_FILE_IMAGE + 1];
    let mut mock = Mock::default();
    let error = spawn_image_with(&image, "/child", &options(&[], &[]), &mut mock).unwrap_err();
    assert_eq!(error, SpawnError::TooLarge);
    assert!(mock.calls().is_empty());
}

/// A mock whose `SELF_PROC` scratch mapping is real memory the direct reader can fill.
fn object_mock() -> Mock {
    Mock {
        real_self_map: true,
        scratch: RefCell::new(Vec::with_capacity(2 * STACK_SIZE)),
        ..Mock::default()
    }
}

/// A reader that hands `image` out in whatever pieces the loader asks for.
fn elf_reader(image: &[u8]) -> impl FnMut(&mut [u8]) -> Result<usize, Errno> + '_ {
    let mut offset = 0usize;
    move |buffer| {
        let take = (image.len() - offset).min(buffer.len());
        buffer[..take].copy_from_slice(&image[offset..offset + take]);
        offset += take;
        Ok(take)
    }
}

#[test]
fn an_object_image_is_not_staged_through_a_second_full_copy() {
    let image = child_elf(false, false);
    let mut mock = object_mock();
    let child = spawn_object_image_with(
        image.len(),
        elf_reader(&image),
        |_| Err(SpawnError::NotFound),
        "/child",
        &options(&["/child"], &[]),
        b"/",
        &[],
        None,
        &mut mock,
    )
    .unwrap();
    assert_eq!(child, CHILD);
    let calls = mock.calls();
    let image_copy_bytes: usize = calls
        .iter()
        .take_while(|call| !matches!(call, Call::ProcCreate))
        .map(|call| match call {
            Call::WriteParentMem { len, .. } | Call::CopyMapping { len, .. } => *len,
            _ => 0,
        })
        .sum();
    assert_eq!(
        image_copy_bytes, 0,
        "the file bytes must reach the memory object without a whole-image staging copy: {calls:?}"
    );
    assert_eq!(calls.first(), Some(&Call::MemobjCreate(4096)));
}

#[test]
fn an_object_image_read_failure_closes_the_object_without_a_child() {
    let mut mock = object_mock();
    let error = spawn_object_image_with(
        4096,
        |_buffer| Err(Errno::EIO),
        |_| Err(SpawnError::NotFound),
        "/child",
        &options(&[], &[]),
        b"/",
        &[],
        None,
        &mut mock,
    )
    .unwrap_err();
    assert_eq!(error, SpawnError::Sys(Errno::EIO));
    let calls = mock.calls();
    assert!(calls.contains(&Call::HandleClose(MEMOBJ.0)), "{calls:?}");
    assert!(!calls.iter().any(|call| matches!(call, Call::ProcCreate)));
    assert!(calls.iter().any(|call| matches!(
        call,
        Call::Unmap { proc, .. } if *proc == Handle::SELF_PROC.0
    )));
}

#[test]
fn a_truncated_object_image_fails_closed() {
    let mut reads = 0usize;
    let mut mock = object_mock();
    let error = spawn_object_image_with(
        4096,
        |buffer| {
            reads += 1;
            if reads == 1 {
                buffer[..100].fill(0x7F);
                Ok(100)
            } else {
                Ok(0)
            }
        },
        |_| Err(SpawnError::NotFound),
        "/child",
        &options(&[], &[]),
        b"/",
        &[],
        None,
        &mut mock,
    )
    .unwrap_err();
    assert_eq!(error, SpawnError::Sys(Errno::EIO));
    let calls = mock.calls();
    assert!(calls.contains(&Call::HandleClose(MEMOBJ.0)), "{calls:?}");
    assert!(!calls.iter().any(|call| matches!(call, Call::ProcCreate)));
}

#[test]
fn an_object_image_over_the_bound_is_rejected_before_any_object() {
    let mut mock = object_mock();
    let error = spawn_object_image_with(
        MAX_FILE_IMAGE + 1,
        |_buffer| Ok(0),
        |_| Err(SpawnError::NotFound),
        "/child",
        &options(&[], &[]),
        b"/",
        &[],
        None,
        &mut mock,
    )
    .unwrap_err();
    assert_eq!(error, SpawnError::TooLarge);
    assert!(mock.calls().is_empty());
}

#[test]
fn an_object_image_applies_credentials_with_the_same_open_handle() {
    let image = child_elf(true, false);
    let interpreter = interp_elf();
    let mut mock = object_mock();
    let child = spawn_object_image_with(
        image.len(),
        elf_reader(&image),
        |path| {
            assert_eq!(path, "/usr/lib/ld.so");
            Ok(interpreter.clone())
        },
        "/child",
        &options(&["/child"], &[]),
        b"/",
        &[],
        Some((FILE, false)),
        &mut mock,
    )
    .unwrap();
    assert_eq!(child, CHILD);
    let calls = mock.calls();
    assert_eq!(
        calls
            .iter()
            .filter(|call| matches!(call, Call::ExecCred { .. }))
            .count(),
        1,
        "{calls:?}"
    );
    assert!(calls.contains(&Call::ExecCred {
        proc: CHILD.0,
        file: FILE.0,
        nosuid: false,
        image: MEMOBJ.0,
        interp: MEMOBJ.0,
    }));
    let exec = calls
        .iter()
        .position(|call| matches!(call, Call::ExecCred { .. }))
        .unwrap();
    let thread = calls
        .iter()
        .position(|call| matches!(call, Call::ThreadCreate { .. }))
        .unwrap();
    assert!(exec < thread, "credentials must precede the first thread");
}

#[test]
fn a_file_image_spawn_carries_cwd_fdmap_and_exec_credential() {
    let image = child_elf(false, false);
    let mut mock = object_mock();
    let child = spawn_object_image_with(
        image.len(),
        elf_reader(&image),
        |_| Err(SpawnError::NotFound),
        "/child",
        &options(&["/child"], &[]),
        b"/home/raven",
        &[SpawnFd {
            fd: 1,
            handle: FILE.0,
            kind: 3,
            status: 1,
            event: 0,
        }],
        Some((FILE, false)),
        &mut mock,
    )
    .unwrap();
    assert_eq!(child, CHILD);
    let calls = mock.calls();
    assert!(calls.contains(&Call::HandleTransfer {
        dest: CHILD.0,
        source: FILE.0,
    }));
    let exec = calls
        .iter()
        .position(|call| matches!(call, Call::ExecCred { .. }))
        .expect("the opened image is the exec credential source");
    assert_eq!(
        calls[exec],
        Call::ExecCred {
            proc: CHILD.0,
            file: FILE.0,
            nosuid: false,
            image: MEMOBJ.0,
            interp: Handle::NONE.0,
        }
    );
    let thread = calls
        .iter()
        .position(|call| matches!(call, Call::ThreadCreate { .. }))
        .expect("first thread");
    assert!(exec < thread, "credentials must precede the first thread");
    let stack = mock.image.borrow();
    assert!(
        stack
            .windows(b"/home/raven".len())
            .any(|word| word == b"/home/raven"),
        "the child cwd must reach the stack image"
    );
}

#[test]
fn an_object_image_keeps_the_copy_tail_and_bss_zero_pages() {
    let image = child_elf(false, true);
    let mut mock = object_mock();
    spawn_object_image_with(
        image.len(),
        elf_reader(&image),
        |_| Err(SpawnError::NotFound),
        "/child",
        &options(&[], &[]),
        b"/",
        &[],
        None,
        &mut mock,
    )
    .unwrap();
    let calls = mock.calls();
    assert!(
        calls
            .iter()
            .any(|call| matches!(call, Call::CopyMapping { len: 0x800, .. })),
        "the partial file page keeps its CopyTail fill: {calls:?}"
    );
    // The rest of the tail page stays zero because it comes from a fresh, zero-filled object;
    // only the file bytes are copied into it.
    assert!(
        calls.iter().any(|call| matches!(
            call,
            Call::Map {
                proc,
                memobj,
                len: 0x1000,
                ..
            } if *proc == CHILD.0 && *memobj == MEMOBJ.0
        )),
        "the BSS part of the tail page keeps its zero mapping: {calls:?}"
    );
}

#[test]
fn exec_spawn_applies_credentials_before_the_first_thread() {
    let elf = child_elf(false, false);
    let mut mock = Mock::default();
    let child = spawn_image_with_exec(
        &elf,
        "/child",
        &options(&["/child"], &[]),
        FILE,
        false,
        &mut mock,
    )
    .unwrap();
    assert_eq!(child, CHILD);
    let calls = mock.calls();
    let exec = calls
        .iter()
        .position(|call| matches!(call, Call::ExecCred { .. }))
        .expect("exec credentials");
    assert_eq!(
        calls[exec],
        Call::ExecCred {
            proc: CHILD.0,
            file: FILE.0,
            nosuid: false,
            image: MEMOBJ.0,
            interp: Handle::NONE.0,
        }
    );
    let stack_image = calls
        .iter()
        .enumerate()
        .skip(exec + 1)
        .find(|(_, call)| matches!(call, Call::WriteParentMem { .. }))
        .map(|(index, _)| index)
        .expect("stack image write after credentials");
    assert!(
        exec < stack_image,
        "credentials at {exec} must precede the auxv/stack image at {stack_image}: {calls:?}"
    );
    let thread = calls
        .iter()
        .position(|call| matches!(call, Call::ThreadCreate { .. }))
        .expect("thread create");
    assert!(exec < thread, "credentials must precede the first thread");
}

#[test]
fn exec_spawn_failure_closes_the_child_before_a_thread_starts() {
    let elf = child_elf(false, false);
    let mut mock = Mock {
        fail_exec: true,
        ..Mock::default()
    };
    let error = spawn_image_with_exec(
        &elf,
        "/child",
        &options(&["/child"], &[]),
        FILE,
        true,
        &mut mock,
    )
    .unwrap_err();
    assert_eq!(error, SpawnError::Sys(Errno::EIO));
    let calls = mock.calls();
    assert!(matches!(
        calls.last(),
        Some(Call::HandleClose(handle)) if *handle == CHILD.0
    ));
    assert!(
        !calls
            .iter()
            .any(|call| matches!(call, Call::ThreadCreate { .. }))
    );
}

#[test]
fn libc_auxv_carries_the_initfs_offset() {
    let main = child_elf(false, false);
    let elf = Elf::parse(&main, target_machine(), USER_MIN..USER_END).unwrap();
    let (auxv, len) = build_auxv(&elf, 0, 0, Some(0x4000), None, TEST_ID, false);
    let pairs = &auxv[..len];
    assert!(pairs.contains(&(AT_RAVEN_LIBC, 0x4000)));
}

#[test]
fn cwd_is_published_as_at_raven_cwd() {
    let mut buffer = vec![0u8; TEST_BUFFER];
    let (_, sp0) = build_stack(
        &mut buffer,
        TEST_TOP,
        "/child",
        &[],
        &[],
        b"/usr/bin",
        &[(AT_RAVEN_CWD, 0)],
        &[0; 16],
        "x86_64",
    )
    .expect("stack image");
    let argc = word(&buffer, sp0);
    let word_size = WORD as u64;
    let auxv0 = sp0 + word_size * (argc as u64 + 3);
    let mut index = 0u64;
    let mut cwd = None;
    loop {
        let key = word(&buffer, auxv0 + index * 2 * word_size);
        if key == 0 {
            break;
        }
        if key == AT_RAVEN_CWD {
            cwd = Some(word(&buffer, auxv0 + (index * 2 + 1) * word_size));
        }
        index += 1;
    }
    let cwd = cwd.expect("AT_RAVEN_CWD is present");
    assert_eq!(bytes_at(&buffer, cwd), b"/usr/bin");
}

#[test]
fn an_invalid_cwd_is_rejected_by_the_stack_builder() {
    let mut buffer = vec![0u8; TEST_BUFFER];
    for cwd in [b"".as_slice(), b"bin".as_slice(), b"/bad\0path".as_slice()] {
        assert!(matches!(
            build_stack(
                &mut buffer,
                TEST_TOP,
                "/child",
                &[],
                &[],
                cwd,
                &[],
                &[0; 16],
                "x86_64"
            ),
            Err(SpawnError::BadCwd)
        ));
    }
}

#[test]
fn a_megabyte_image_is_read_in_a_few_chunks() {
    let size = 984_000usize;
    let mut offset = 0usize;
    let mut calls = 0usize;
    let data = collect_exact(size, |buffer| {
        calls += 1;
        let length = (size - offset).min(buffer.len());
        buffer.get_mut(..length).expect("chunk").fill(0x5A);
        offset += length;
        Ok(length)
    })
    .expect("read");
    assert_eq!(data.len(), size);
    assert_eq!(calls, 1, "one known-size read must not probe EOF");
    assert!(data.iter().all(|byte| *byte == 0x5A));
}

#[test]
fn an_image_larger_than_the_bound_is_rejected() {
    let result = collect_exact(MAX_FILE_IMAGE + 1, |_buffer| Ok(0));
    assert!(matches!(result, Err(SpawnError::TooLarge)));
}

#[test]
fn a_short_read_is_an_io_error() {
    let mut calls = 0usize;
    let result = collect_exact(10, |buffer| {
        calls += 1;
        let length = if calls == 1 { 4 } else { 0 };
        buffer.get_mut(..length).expect("chunk").fill(1);
        Ok(length)
    });
    assert!(matches!(result, Err(SpawnError::Sys(Errno::EIO))));
    assert_eq!(calls, 2);
}

/// CONTRACTS C8: `_start` receives `sp0` in `rdi` (x86-64), `x0` (aarch64) or `a0` (riscv64).
///
/// The trampoline may copy the argument register into the stack register and align that stack
/// register before the Rust entry, but it must not write the argument register. If it derives
/// `sp0` from `rsp`/`sp` instead, it overwrites the C8 carrier and `__raven_start` receives a
/// value the kernel did not put there. This asserts the real trampoline source, the same way the
/// C4 kernel-entry conformance test pins its `rdi`. A runtime comparison of the two registers
/// cannot catch this, because the kernel sets both to `sp0`.
#[test]
fn c8_start_keeps_the_argument_register() {
    let source = include_str!("../../../userland/rt/src/entry.rs");
    for (arch, branch, carrier, writes) in [
        (
            "x86_64",
            "call __raven_start",
            "mov %rdi, %rsp",
            &["mov %rsp, %rdi", "mov %esp, %edi"][..],
        ),
        (
            "aarch64",
            "bl __raven_start",
            "mov sp, x0",
            &["mov x0, sp", "and x0, x0"][..],
        ),
        (
            "riscv64",
            "call __raven_start",
            "mv sp, a0",
            &["mv a0, sp"][..],
        ),
    ] {
        let trampoline = start_trampoline(source, arch, branch);
        for write in writes {
            assert!(
                !trampoline.contains(write),
                "C8: the {arch} `_start` must pass the argument register through to \
                 __raven_start, but it writes it: {write:?} in {trampoline}"
            );
        }
        assert!(
            trampoline.contains(carrier),
            "C8: the {arch} `_start` must load the stack register from the argument register \
             with {carrier:?}, got: {trampoline}"
        );
    }
}

fn start_trampoline<'a>(source: &'a str, arch: &str, branch: &str) -> &'a str {
    let marker = format!("target_arch = \"{arch}\"");
    let guard = source.find(&marker).expect("architecture asm block");
    let start = source[guard..]
        .find("\"_start:\"")
        .map(|at| guard + at)
        .expect("`_start` label");
    let end = source[start..]
        .find(branch)
        .map(|at| start + at)
        .expect("__raven_start call");
    &source[start..end]
}

#[test]
fn spawn_pie_and_interp_are_randomized() {
    let mut main = child_elf(true, false);
    put_u16(&mut main, 16, 3);
    let interpreter = interp_elf();
    let mut pies = Vec::new();
    let mut interps = Vec::new();
    for seed in 1..=4u8 {
        let mut mock = Mock {
            vary_entropy: true,
            entropy: RefCell::new(seed.wrapping_mul(7)),
            ..Mock::default()
        };
        spawn_image_with_interp(
            &main,
            Some(&interpreter),
            "/child",
            &options(&[], &[]),
            &mut mock,
        )
        .unwrap();
        let calls = mock.calls();
        let pie = calls.iter().find_map(|call| match call {
            Call::Map { proc, addr, .. }
                if *proc == CHILD.0
                    && *addr as u64 >= MAIN_PIE_BASE
                    && *addr as u64 - MAIN_PIE_BASE < PIE_WINDOW =>
            {
                Some(*addr as u64)
            }
            _ => None,
        });
        let interp = calls.iter().find_map(|call| match call {
            Call::Map { proc, addr, .. }
                if *proc == CHILD.0
                    && *addr as u64 >= INTERP_BASE
                    && *addr as u64 - INTERP_BASE < INTERP_WINDOW =>
            {
                Some(*addr as u64)
            }
            _ => None,
        });
        pies.push(pie.expect("the PIE main image is mapped in its window"));
        interps.push(interp.expect("the interpreter is mapped in its window"));
    }
    for base in pies.iter().chain(interps.iter()) {
        assert!(base.is_multiple_of(PAGE), "base {base:#x} is page aligned");
    }
    assert!(distinct(&pies) >= 2, "PIE bases vary: {pies:?}");
    assert!(
        distinct(&interps) >= 2,
        "interpreter bases vary: {interps:?}"
    );

    let fixed = child_elf(false, false);
    let mut mock = Mock {
        vary_entropy: true,
        ..Mock::default()
    };
    spawn_image_with(&fixed, "/child", &options(&[], &[]), &mut mock).unwrap();
    assert!(
        mock.calls().iter().any(|call| matches!(
            call,
            Call::Map { proc, addr, .. } if *proc == CHILD.0 && *addr == 0x0040_0000
        )),
        "a non-PIE image stays at its linked address"
    );
}

#[test]
fn spawn_stack_is_randomized() {
    let mut main = child_elf(true, false);
    put_u16(&mut main, 16, 3);
    let interpreter = interp_elf();
    let mut stacks = Vec::new();
    for seed in 1..=4u8 {
        let mut mock = Mock {
            vary_entropy: true,
            entropy: RefCell::new(seed.wrapping_mul(11)),
            ..Mock::default()
        };
        spawn_image_with_interp(
            &main,
            Some(&interpreter),
            "/child",
            &options(&[], &[]),
            &mut mock,
        )
        .unwrap();
        let base = mock.calls().iter().find_map(|call| match call {
            Call::Map {
                proc, len, addr, ..
            } if *proc == CHILD.0 && *len == STACK_SIZE => Some(*addr as u64),
            _ => None,
        });
        stacks.push(base.expect("the child stack is mapped"));
    }
    let size = STACK_SIZE as u64;
    let lowest = USER_END - size - (STACK_WINDOW - PAGE);
    for base in &stacks {
        assert!(
            base.is_multiple_of(PAGE),
            "stack base {base:#x} is page aligned"
        );
        assert!(*base >= lowest && *base <= USER_END - size);
    }
    assert!(distinct(&stacks) >= 2, "stack bases vary: {stacks:?}");
}

#[test]
fn spawn_fails_closed_without_entropy() {
    let mut main = child_elf(true, false);
    put_u16(&mut main, 16, 3);
    let interpreter = interp_elf();
    let mut mock = Mock {
        fail_entropy: true,
        ..Mock::default()
    };
    let error = spawn_image_with_interp(
        &main,
        Some(&interpreter),
        "/child",
        &options(&[], &[]),
        &mut mock,
    )
    .unwrap_err();
    assert_eq!(error, SpawnError::Sys(Errno::EAGAIN));
    assert!(
        mock.calls().is_empty(),
        "no process is created without qualified entropy"
    );
}

#[test]
fn zero_canary_is_rejected() {
    assert_eq!(
        nonzero_seed([0u8; RANDOM_LEN]),
        Err(SpawnError::Sys(Errno::EAGAIN)),
        "an all-zero AT_RANDOM is not a guard seed"
    );
    assert!(
        nonzero_seed([7u8; RANDOM_LEN]).is_ok(),
        "a qualified seed is accepted"
    );
}

fn distinct(values: &[u64]) -> usize {
    let mut unique = Vec::new();
    for value in values {
        if !unique.contains(value) {
            unique.push(*value);
        }
    }
    unique.len()
}
