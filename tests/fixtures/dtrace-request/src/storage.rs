// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Serial-controlled real UFS/VFS test; the RAM block backend is explicit, not a disk-driver gate.

#![no_std]
#![no_main]

extern crate alloc;
use alloc::format;
use core::sync::atomic::Ordering;
use raven_abi::{
    errno::Errno,
    types::{Handle, Rights},
};
use raven_dtrace_request_fixture::{command_stack, map_gate, start};
use raven_initfs::Initfs;
use raven_rt::{entry, println, sys};
use raven_trace_demo::{stage, transfer};

entry!(main);

mod matrix;

fn wait_open(path: &str) -> Result<(), &'static str> {
    for attempt in 0..30000 {
        match sys::open(path, 1) {
            Ok(handle) => {
                let _ = sys::close(handle);
                return Ok(());
            }
            Err(error) => {
                if attempt == 0 {
                    println!("dtrace-request-storage: waiting {path}: {error:?}");
                }
                let _ = sys::nanosleep(1_000_000);
            }
        }
    }
    Err("readiness")
}

fn start_provider(initfs: &Initfs<'_>, gate: Handle) -> Result<Handle, &'static str> {
    let provider = stage(initfs, "/provider").map_err(|_| "stage provider")?;
    let transferred = transfer(
        provider.process,
        gate,
        Rights::READ.union(Rights::WRITE).union(Rights::MAP),
    )
    .map_err(|_| "transfer provider gate")?;
    if transferred != Handle(3) {
        return Err("provider gate handle");
    }
    start(&provider).map_err(|_| "start provider")?;
    wait_open("ufs:/")?;
    Ok(provider.process)
}

fn serial_go() -> Result<u8, &'static str> {
    let mut byte = [0];
    for _ in 0..100 {
        if sys::debug_read(&mut byte, 100_000_000) == Ok(1) && matches!(byte[0], b'g' | b'c') {
            return Ok(byte[0]);
        }
    }
    Err("serial release")
}

fn run() -> Result<(), &'static str> {
    let image = raven_rt::map_initfs().map_err(|_| "initfs map")?;
    let initfs = Initfs::parse(image).map_err(|_| "initfs parse")?;
    let gate_handle = raven_trace_demo::memobj_create(4096).map_err(|_| "gate")?;
    let gate = map_gate(gate_handle).map_err(|_| "gate map")?;
    let disk = initfs.get("/pcid").is_some();
    let fail_mapping = initfs.get("/pager-fail-mode").is_some();
    let join_mapping = initfs.get("/pager-join-mode").is_some();
    if disk {
        for program in ["/pcid", "/devd"] {
            let staged = stage(&initfs, program).map_err(|_| "stage device service")?;
            if transfer(staged.process, Handle::ROOT_DEVICE, Rights::ALL)
                .map_err(|_| "device grant")?
                != Handle(3)
            {
                return Err("device grant slot");
            }
            start(&staged).map_err(|_| "start device service")?;
            wait_open(if program == "/pcid" {
                "pci:/"
            } else {
                "disk:0"
            })?;
        }
    }
    for program in ["/initfsd", "/blockd"] {
        if disk && program == "/blockd" {
            raven_rt::spawn::spawn(
                &initfs,
                program,
                &raven_rt::spawn::SpawnOptions {
                    args: &["blockd"],
                    env: &["BLOCKD_DISK=disk:0"],
                },
            )
            .map_err(|_| "spawn remote blockd")?;
            wait_open("block:0")?;
            continue;
        }
        let staged = stage(&initfs, program).map_err(|_| "stage server")?;
        start(&staged).map_err(|_| "start server")?;
        if let Err(error) = wait_open(if program == "/initfsd" {
            "initfs:/etc/blockd.img"
        } else {
            "block:0"
        }) {
            let pid =
                raven_rt::spawn::pid_for_handle(staged.process.0).map_err(|_| "diagnostic pid")?;
            let mut words = [0u64; 62];
            // SAFETY: the live output has exactly the advertised word count.
            let result = unsafe {
                sys::syscall3(0x3a, pid as usize, words.as_mut_ptr() as usize, words.len())
            };
            println!(
                "dtrace-request-storage: {program} diagnostic {result} {:?}",
                &words[41..61]
            );
            return Err(error);
        }
    }
    let provider = start_provider(&initfs, gate_handle)?;
    let vfs = stage(&initfs, "/vfsd").map_err(|_| "stage vfs")?;
    start(&vfs).map_err(|_| "start vfs")?;
    wait_open("file:/")?;
    if initfs.get("/pager-forward-mode").is_some() {
        return matrix::forward_lifecycle(&initfs, provider, gate_handle, gate);
    }
    if initfs.get("/matrix-mode").is_some() {
        return matrix::run(&initfs, gate);
    }
    let client = stage(&initfs, "/client").map_err(|_| "stage client")?;
    let transferred = transfer(
        client.process,
        gate_handle,
        Rights::READ.union(Rights::WRITE).union(Rights::MAP),
    )
    .map_err(|_| "transfer client gate")?;
    if transferred != Handle(3) {
        return Err("client gate handle");
    }
    start(&client).map_err(|_| "start client")?;
    // The host waits for the client's ready line before arming.
    println!("dtrace-request-storage: waiting to arm");
    let completed = serial_go()? == b'c';
    // SAFETY: PROC_HANDLE_INFO takes an existing process handle and no pointer.
    let pid = Errno::from_ret(unsafe { sys::syscall1(0x3e, client.process.0 as usize) })
        .map_err(|_| "client pid")?;
    gate[0].store(1, Ordering::Release);
    let mut collector = stage(&initfs, "/dtrace").map_err(|_| "stage collector")?;
    let pid_string = format!("{pid}");
    collector.stack = command_stack(
        collector.process,
        &["dtrace", "capture", "--pid", &pid_string, "--seconds", "3"],
    )
    .map_err(|_| "collector argv")?;
    start(&collector).map_err(|_| "start collector")?;
    // Host releases only after the shipped CLI has emitted its actual BEGIN frame.
    serial_go()?;
    gate[2].store(1, Ordering::Release);
    for _ in 0..5000 {
        if gate[1].load(Ordering::Acquire) == 1 {
            break;
        }
        let _ = sys::nanosleep(1_000_000);
    }
    if gate[1].load(Ordering::Acquire) != 1 {
        return Err("hold not reached");
    }
    println!("dtrace-request-storage: held before cutoff");
    if completed {
        if join_mapping {
            for _ in 0..5000 {
                if gate[3].load(Ordering::Acquire) == 3 {
                    break;
                }
                let _ = sys::nanosleep(1_000_000);
            }
            if gate[3].load(Ordering::Acquire) != 3 {
                return Err("joiner not started");
            }
            // The marker establishes the held request. This grace period only lets the
            // already-started sibling reach the real join; the trace must prove that edge.
            let _ = sys::nanosleep(20_000_000);
        }
        if fail_mapping {
            for _ in 0..5000 {
                if gate[3].load(Ordering::Acquire) == 2 {
                    break;
                }
                let _ = sys::nanosleep(1_000_000);
            }
            if gate[3].load(Ordering::Acquire) != 2 {
                return Err("VMA removal");
            }
        }
        gate[0].store(2, Ordering::Release);
        let code = sys::proc_wait(client.process).map_err(|_| "client wait")?;
        if (code == 0) == fail_mapping {
            return Err("client outcome");
        }
        println!("dtrace-request-storage: completed before cutoff");
    }
    let code = sys::proc_wait(collector.process).map_err(|_| "collector wait")?;
    if code != 0 {
        return Err("collector not clean");
    }
    gate[0].store(2, Ordering::Release);
    if !completed && sys::proc_wait(client.process).map_err(|_| "client wait")? != 0 {
        return Err("client failed");
    }
    if fail_mapping {
        if gate[3].load(Ordering::Acquire) != 2 {
            return Err("failed mapping outcome");
        }
        println!("dtrace-request-storage: failed mapping verified after successful reply");
    } else {
        if gate[3].load(Ordering::Acquire) != 1 {
            return Err("client data");
        }
        println!("dtrace-request-storage: held read verified after release");
    }
    Ok(())
}

fn main(_: raven_rt::Args) -> i32 {
    match run() {
        Ok(()) => {
            println!("dtrace-request-storage: ok");
            0
        }
        Err(error) => {
            println!("dtrace-request-storage: FAIL {error}");
            1
        }
    }
}
