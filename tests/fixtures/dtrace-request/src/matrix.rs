// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! §9: distinct cold UFS reads in one running fixture, without changing production services.
use alloc::format;
use core::sync::atomic::{AtomicU32, Ordering};
use raven_abi::types::{Handle, Rights, prot};
use raven_dtrace_core::capture_serial::{Begin, End, Frame, Mode, Reason, encode};
use raven_dtrace_user::{
    capture_args::Selection,
    capture_live::{BATCH, Backend},
    capture_sys::CaptureKernel,
};
use raven_initfs::Initfs;
use raven_rt::{println, sys};
use raven_trace_demo::{Staged, memobj_create, stage, transfer};

struct Job {
    staged: Staged,
    gate: &'static [AtomicU32; 4],
    pid: u64,
}

fn wait(gate: &[AtomicU32; 4], word: usize, value: u32) -> Result<(), &'static str> {
    for _ in 0..10000 {
        if gate[word].load(Ordering::Acquire) == value {
            return Ok(());
        }
        let _ = sys::nanosleep(1_000_000);
    }
    Err("matrix barrier timeout")
}

fn client(initfs: &Initfs<'_>, file: &str, mode: &str) -> Result<Job, &'static str> {
    let mut staged = stage(initfs, "/client").map_err(|_| "stage matrix client")?;
    let object = memobj_create(4096).map_err(|_| "client barrier")?;
    let address = sys::map_object(object, 0, 4096, prot::READ | prot::WRITE, true)
        .map_err(|_| "controller barrier map")?;
    // SAFETY: this live, retained shared page contains only aligned AtomicU32 barriers.
    let gate = unsafe { &*(address as *const [AtomicU32; 4]) };
    let rights = Rights::READ.union(Rights::WRITE).union(Rights::MAP);
    if transfer(staged.process, object, rights).map_err(|_| "client barrier transfer")? != Handle(3)
    {
        return Err("client barrier slot");
    }
    staged.stack =
        super::command_stack(staged.process, &["client", file, mode]).map_err(|_| "client argv")?;
    // SAFETY: PROC_HANDLE_INFO takes a valid process handle and no pointer.
    let pid = raven_abi::errno::Errno::from_ret(unsafe {
        sys::syscall1(0x3e, staged.process.0 as usize)
    })
    .map_err(|_| "client pid")? as u64;
    super::start(&staged).map_err(|_| "start matrix client")?;
    wait(gate, 1, 7)?;
    Ok(Job { staged, gate, pid })
}

fn finish(job: &Job) -> Result<(), &'static str> {
    if sys::proc_wait(job.staged.process).map_err(|_| "client wait")? != 0
        || job.gate[3].load(Ordering::Acquire) != 1
    {
        return Err("independent client data/exit");
    }
    let _ = sys::handle_close(job.staged.process);
    Ok(())
}

fn terminate(process: Handle) -> Result<(), &'static str> {
    sys::proc_terminate(process, -9).map_err(|_| "terminate process")?;
    if sys::proc_wait(process).map_err(|_| "terminated process wait")? != -9 {
        return Err("terminated process exit");
    }
    sys::handle_close(process).map_err(|_| "close terminated process")
}

pub fn forward_lifecycle(
    initfs: &Initfs<'_>,
    provider: Handle,
    provider_gate: Handle,
    gate: &[AtomicU32; 4],
) -> Result<(), &'static str> {
    let file = "file:/mnt/cancel.bin";
    let owner = client(initfs, file, "forward-owner")?;
    let joiner = client(initfs, file, "forward-join")?;
    let sample = || raven_rt::observe::process(joiner.pid as u32).map_err(|_| "joiner counters");
    let before = sample()?.major_faults;
    gate[0].store(3, Ordering::Release);
    owner.gate[2].store(1, Ordering::Release);
    wait(gate, 1, 3)?;
    joiner.gate[2].store(1, Ordering::Release);
    let mut joined = false;
    for _ in 0..10000 {
        if sample()?.major_faults > before && joiner.gate[3].load(Ordering::Acquire) == 0 {
            joined = true;
            break;
        }
        let _ = sys::nanosleep(1_000_000);
    }
    if !joined {
        return Err("optional fault did not join");
    }
    terminate(owner.staged.process)?;
    gate[0].store(0, Ordering::Release);
    finish(&joiner)?;
    println!("dtrace-request-storage: optional joiner survived caller exit");

    let file = "file:/mnt/restart.bin";
    let owner = client(initfs, file, "forward-owner")?;
    gate[1].store(0, Ordering::Release);
    gate[0].store(3, Ordering::Release);
    owner.gate[2].store(1, Ordering::Release);
    wait(gate, 1, 3)?;
    terminate(provider)?;
    if sys::proc_wait(owner.staged.process).map_err(|_| "dead provider client wait")? != -10 {
        return Err("dead provider did not deliver SIGBUS");
    }
    let _ = sys::handle_close(owner.staged.process);
    gate[0].store(0, Ordering::Release);
    let _replacement = super::start_provider(initfs, provider_gate)?;
    // The existing mount is bound to the dead provider. A new mount is a
    // new filesystem instance; neither the old OFD nor its grant can rebind.
    raven_rt::fs::umount("/mnt").map_err(|_| "unmount retired provider")?;
    raven_rt::fs::mount("/mnt", "ufs:").map_err(|_| "mount replacement provider")?;
    let restarted = client(initfs, file, "forward-owner")?;
    restarted.gate[2].store(1, Ordering::Release);
    finish(&restarted)?;
    println!("dtrace-request-storage: provider death delivered SIGBUS; restart verified");
    Ok(())
}

fn collector(initfs: &Initfs<'_>, phase: &str, pid: u64) -> Result<Staged, &'static str> {
    let mut collector = stage(initfs, "/dtrace").map_err(|_| "stage matrix collector")?;
    let pid = format!("{pid}");
    let args = if phase == "service" {
        ["dtrace", "capture", "--service", "file", "--seconds", "3"]
    } else {
        ["dtrace", "capture", "--pid", &pid, "--seconds", "3"]
    };
    collector.stack = super::command_stack(collector.process, &args).map_err(|_| "capture argv")?;
    super::start(&collector).map_err(|_| "start matrix collector")?;
    // The host sends g only after observing the shipped CLI's actual BEGIN.
    super::serial_go()?;
    Ok(collector)
}

pub fn run(initfs: &Initfs<'_>, provider: &[AtomicU32; 4]) -> Result<(), &'static str> {
    for phase in ["held", "completed", "service", "cancelled"] {
        let selected = client(initfs, &format!("file:/mnt/{phase}.txt"), "matrix")?;
        let foreign = client(initfs, "file:/mnt/foreign.txt", "matrix")?;
        provider[1].store(0, Ordering::Release);
        provider[0].store(1, Ordering::Release);
        println!(
            "dtrace-acceptance: phase={phase} pid={} foreign={}",
            selected.pid, foreign.pid
        );
        let capture = collector(initfs, phase, selected.pid)?;
        selected.gate[2].store(1, Ordering::Release);
        wait(provider, 1, 1)?;
        println!("dtrace-acceptance: selected request held");
        foreign.gate[2].store(1, Ordering::Release);
        if phase != "held" {
            if phase == "cancelled" {
                sys::proc_terminate(selected.staged.process, -9).map_err(|_| "terminate caller")?;
                if sys::proc_wait(selected.staged.process).map_err(|_| "dead caller wait")? != -9 {
                    return Err("dead caller stored code");
                }
            }
            provider[0].store(2, Ordering::Release);
            if phase != "cancelled" {
                finish(&selected)?;
            }
            finish(&foreign)?;
            println!("dtrace-acceptance: concurrent clients verified");
        }
        if sys::proc_wait(capture.process).map_err(|_| "matrix collector wait")? != 0 {
            return Err("matrix capture not clean");
        }
        if phase == "held" {
            provider[0].store(2, Ordering::Release);
            finish(&selected)?;
            finish(&foreign)?;
            println!("dtrace-acceptance: held data verified after cutoff");
        }
        if phase == "cancelled" {
            let recovery = client(initfs, "file:/mnt/recovery.txt", "matrix")?;
            recovery.gate[2].store(1, Ordering::Release);
            finish(&recovery)?;
            println!("dtrace-acceptance: late reply verified");
        }
        let _ = sys::handle_close(capture.process);
    }
    if initfs.get("/matrix-overflow").is_some() {
        overflow(initfs, provider)?;
    }
    println!("dtrace-acceptance: matrix ok");
    Ok(())
}

fn emit(frame: Frame) -> Result<(), &'static str> {
    let line = encode(frame).ok_or("frame encode")?;
    sys::debug_write(line.as_bytes()).map_err(|_| "frame export")?;
    Ok(())
}

fn overflow(initfs: &Initfs<'_>, provider: &[AtomicU32; 4]) -> Result<(), &'static str> {
    let job = client(initfs, "file:/mnt/overflow.txt", "overflow")?;
    provider[1].store(0, Ordering::Release);
    provider[0].store(1, Ordering::Release);
    let mut kernel = CaptureKernel;
    let generation = kernel
        .begin(Selection::Pid(job.pid, false), 60000)
        .map_err(|_| "raw begin")?;
    let info = kernel.info(generation).map_err(|_| "raw info")?;
    emit(Frame::Begin(Begin {
        generation,
        mode: Mode::Pid,
        target: job.pid,
        flags: 0,
        start_ns: info.start_ns,
        deadline_ns: info.deadline_ns,
    }))?;
    job.gate[2].store(1, Ordering::Release);
    wait(provider, 1, 1)?;
    job.gate[0].store(3, Ordering::Release);
    wait(job.gate, 3, 5)?;
    kernel.seal(generation).map_err(|_| "raw seal")?;
    // The existing fault-safe control ABI consumes one popped record on copyout
    // failure and accounts it as copy_lost. Exercise the real path, not a forged footer.
    // SAFETY: this deliberately unmapped destination is passed to the kernel's
    // fault-safe copyout, exactly as in the raw-control fixture.
    let copy = raven_abi::errno::Errno::from_ret(unsafe {
        sys::syscall6(
            raven_dtrace_core::capture_abi::CAPTURE,
            raven_dtrace_core::capture_abi::READ,
            generation as usize,
            0x3000_0000,
            1,
            raven_dtrace_core::capture::RECORD_BYTES,
            0,
        )
    });
    if copy != Err(raven_abi::errno::Errno::EFAULT) {
        return Err("raw copyout fault");
    }
    let mut emitted = 0;
    loop {
        let mut batch = [raven_dtrace_core::capture::CaptureRecord::EMPTY; BATCH];
        let count = kernel
            .read(generation, &mut batch)
            .map_err(|_| "raw drain")?;
        if count == 0 {
            break;
        }
        for record in &batch[..count] {
            emit(Frame::Event(generation, *record))?;
            emitted += 1;
        }
    }
    let info = kernel.info(generation).map_err(|_| "raw final info")?;
    let full = info.cpus.iter().map(|cpu| cpu.dropped_full).sum::<u64>();
    if full == 0
        || info.copy_lost != 1
        || info.pending != 0
        || info.attempts != emitted + full + info.copy_lost
    {
        return Err("raw overflow accounting");
    }
    emit(Frame::End(End {
        generation,
        cut_ns: info.cut_ns,
        attempts: info.attempts,
        emitted,
        full,
        unsupported: info.unsupported_cpu,
        copy: info.copy_lost,
        coverage: info.coverage_miss,
        discard: 0,
        reason: Reason::Stop,
    }))?;
    kernel.end(generation).map_err(|_| "raw release")?;
    println!(
        "dtrace-acceptance: overflow attempts={} emitted={emitted} full={full}",
        info.attempts
    );
    provider[0].store(2, Ordering::Release);
    finish(&job)?;
    Ok(())
}
