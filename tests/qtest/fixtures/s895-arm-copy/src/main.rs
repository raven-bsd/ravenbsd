// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! S895 aarch64 usercopy shape, fault and cost fixture.
//!
//! Runs as `/init` on the qtest image, so the only usercopy load is this program plus the
//! kernel's own boot copies. The perf phase copies 4096 bytes through a pipe from a page-aligned
//! source and then from the same source offset by one byte. On aarch64 the aligned copy takes the
//! FreeBSD lead-in/bulk/tail shape and the unaligned copy takes the byte loop, so the ratio is a
//! deterministic, host-speed-independent proof that the bulk path is active. The same fixture
//! checks exact contents, the short-length matrix, a page-boundary copy and the EFAULT matrix.

#![no_std]
#![no_main]
#![allow(unsafe_code)] // Raw syscalls for PROTECT; every block has a SAFETY comment.

use raven_abi::errno::Errno;
use raven_abi::syscall::Syscall;
use raven_abi::types::{Handle, clock};
use raven_rt::entry;
use raven_rt::pipe::pipe;
use raven_rt::println;
use raven_rt::sys::{
    clock_get, close, map_anonymous, read, syscall3, syscall6, unmap, write,
};

entry!(main);

/// Page size.
const PAGE: usize = 4096;
/// Copy length of the measured phase: one full pipe ring, so one syscall's copy dwarfs the
/// syscall and wait-queue overhead and the ratio reflects the loop.
const COPY: usize = 64 * 1024;
/// Pages mapped for the measured buffers (`COPY` plus the one-byte unaligned offset).
const COPY_PAGES: usize = COPY / PAGE + 1;
/// Measured iterations per trial.
const ITERS: usize = 500;
/// Interleaved trials; the verdict uses the fastest aligned and fastest unaligned sample so a
/// host deschedule during one trial cannot decide the ratio.
const TRIALS: usize = 5;
/// Copy length of the page-boundary check.
const BOUNDARY: usize = PAGE;
/// Minimum aligned/unaligned ratio on aarch64, in thousandths.
const RATIO_MIN_MILLI: u64 = 1250;
/// Cheap copies after the workload that force the periodic kernel histogram line out.
const PADDING: usize = 2048;

fn fill(buffer: &mut [u8]) {
    for (index, byte) in buffer.iter_mut().enumerate() {
        *byte = (index as u8) ^ 0x5a;
    }
}

fn now_ns() -> Result<u64, Errno> {
    let time = clock_get(clock::MONOTONIC)?;
    let seconds = u64::try_from(time.tv_sec).map_err(|_| Errno::EINVAL)?;
    let nanos = u64::try_from(time.tv_nsec).map_err(|_| Errno::EINVAL)?;
    Ok(seconds
        .saturating_mul(1_000_000_000)
        .saturating_add(nanos))
}

fn phase(
    writer: Handle,
    reader: Handle,
    source: &[u8],
    destination: &mut [u8],
) -> Result<u64, Errno> {
    if source.len() != destination.len() {
        return Err(Errno::EINVAL);
    }
    let start = now_ns()?;
    for _ in 0..ITERS {
        if write(writer, source)? != source.len() {
            return Err(Errno::EIO);
        }
        if read(reader, destination)? != destination.len() {
            return Err(Errno::EIO);
        }
    }
    let end = now_ns()?;
    end.checked_sub(start).ok_or(Errno::EIO)
}

fn roundtrip(
    writer: Handle,
    reader: Handle,
    source: &[u8],
    destination: &mut [u8],
) -> Result<(), Errno> {
    if source.len() != destination.len() {
        return Err(Errno::EINVAL);
    }
    if write(writer, source)? != source.len() {
        return Err(Errno::EIO);
    }
    if read(reader, destination)? != destination.len() {
        return Err(Errno::EIO);
    }
    Ok(())
}

fn expect_fault(result: Result<usize, Errno>, name: &str) -> bool {
    match result {
        Err(Errno::EFAULT) => {
            println!("s895: fault {name} ok");
            true
        }
        other => {
            println!("s895: fail fault {name}: {other:?}");
            false
        }
    }
}

/// Run one `copy_from_user` fault case on a fresh pipe whose ring offset is zero.
fn fault_write(source: &[u8], name: &str) -> Result<bool, Errno> {
    let (reader, writer) = pipe()?;
    let result = write(writer, source);
    let _ = close(reader);
    let _ = close(writer);
    Ok(expect_fault(result, name))
}

/// Run one `copy_to_user` fault case on a fresh pipe whose ring offset is zero.
fn fault_read(fill: &[u8], destination: &mut [u8], name: &str) -> Result<bool, Errno> {
    if fill.len() != destination.len() {
        return Err(Errno::EINVAL);
    }
    let (reader, writer) = pipe()?;
    let result = match write(writer, fill) {
        Ok(written) if written == fill.len() => read(reader, destination),
        Ok(_) => Err(Errno::EIO),
        Err(error) => Err(error),
    };
    let _ = close(reader);
    let _ = close(writer);
    Ok(expect_fault(result, name))
}

fn main(_args: raven_rt::Args) -> i32 {
    match run() {
        Ok(code) => code,
        Err(error) => {
            println!("s895: fail io: {error:?}");
            1
        }
    }
}

fn run() -> Result<i32, Errno> {
    let src_base = map_anonymous(COPY_PAGES * PAGE)?;
    let dst_base = map_anonymous(COPY_PAGES * PAGE)?;
    let good_base = map_anonymous(2 * PAGE)?;
    let bad_src_base = map_anonymous(2 * PAGE)?;
    let bad_dst_base = map_anonymous(2 * PAGE)?;
    let prot_base = map_anonymous(PAGE)?;

    // SAFETY: every pointer is a distinct live anonymous mapping of at least the slice length;
    // the PROT_NONE page is not dereferenced from Rust.
    let (src_map, dst_map, good, bad_src, bad_dst, prot_page) = unsafe {
        (
            core::slice::from_raw_parts_mut(src_base as *mut u8, COPY_PAGES * PAGE),
            core::slice::from_raw_parts_mut(dst_base as *mut u8, COPY_PAGES * PAGE),
            core::slice::from_raw_parts_mut(good_base as *mut u8, 2 * PAGE),
            core::slice::from_raw_parts_mut(bad_src_base as *mut u8, 2 * PAGE),
            core::slice::from_raw_parts_mut(bad_dst_base as *mut u8, 2 * PAGE),
            core::slice::from_raw_parts_mut(prot_base as *mut u8, PAGE),
        )
    };
    fill(src_map);
    fill(dst_map);
    fill(good);
    fill(prot_page);

    let (reader, writer) = pipe()?;

    // Measured IPC cell: a full 64 KiB pipe ring per round trip, page-aligned then offset by one
    // byte. Trials are interleaved and each verdict uses its fastest sample.
    let mut aligned_ns = u64::MAX;
    let mut unaligned_ns = u64::MAX;
    for _ in 0..TRIALS {
        let aligned = phase(writer, reader, &src_map[..COPY], &mut dst_map[..COPY])?;
        if dst_map[..COPY] != src_map[..COPY] {
            println!("s895: fail aligned contents");
            return Ok(1);
        }
        aligned_ns = aligned_ns.min(aligned);
        let unaligned =
            phase(writer, reader, &src_map[1..COPY + 1], &mut dst_map[1..COPY + 1])?;
        if dst_map[1..COPY + 1] != src_map[1..COPY + 1] {
            println!("s895: fail unaligned contents");
            return Ok(1);
        }
        unaligned_ns = unaligned_ns.min(unaligned);
    }
    println!("s895: contents ok");

    // Exact-length matrix across the lead-in, bulk and tail boundaries.
    let lengths = [
        1usize, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 31, 32, 33, 63, 64, 65, 127, 128, 129, 255, 256,
        257, 511, 512, 513, 1023, 1024, 1025, 4095, 4096,
    ];
    for &length in &lengths {
        dst_map[..length].fill(0xff);
        roundtrip(writer, reader, &src_map[..length], &mut dst_map[..length])?;
        if dst_map[..length] != src_map[..length] {
            println!("s895: fail length {length}");
            return Ok(1);
        }
    }
    println!("s895: lengths ok");

    // A page-boundary copy, aligned and unaligned.
    roundtrip(
        writer,
        reader,
        &good[PAGE - 2048..PAGE + 2048],
        &mut dst_map[2048..2048 + BOUNDARY],
    )?;
    if dst_map[2048..2048 + BOUNDARY] != good[PAGE - 2048..PAGE + 2048] {
        println!("s895: fail boundary aligned");
        return Ok(1);
    }
    roundtrip(writer, reader, &good[1..BOUNDARY + 1], &mut dst_map[..BOUNDARY])?;
    if dst_map[..BOUNDARY] != good[1..BOUNDARY + 1] {
        println!("s895: fail boundary unaligned");
        return Ok(1);
    }
    println!("s895: boundary ok");

    // Each fault case uses a fresh pipe: the ring offset starts at zero, so the kernel-side
    // pointer is 8-aligned and the copy takes the bulk or tail path under test. An odd-length
    // copy on a shared ring would leave it misaligned and silently select the byte path.
    let bad_src_second = bad_src_base + PAGE;
    unmap(Handle::SELF_PROC, bad_src_second, PAGE)?;
    let bad_dst_second = bad_dst_base + PAGE;
    unmap(Handle::SELF_PROC, bad_dst_second, PAGE)?;

    // copy_from_user: 8192 faults in the bulk loop, 4103 faults in the 7-byte tail.
    if !fault_write(&bad_src[..2 * PAGE], "bulk-read")? {
        return Ok(1);
    }
    if !fault_write(&bad_src[..PAGE + 7], "tail-read")? {
        return Ok(1);
    }

    // copy_to_user: the same two shapes into the unmapped second page of `bad_dst`.
    if !fault_read(&good[..2 * PAGE], &mut bad_dst[..2 * PAGE], "bulk-write")? {
        return Ok(1);
    }
    if !fault_read(&good[..PAGE + 7], &mut bad_dst[..PAGE + 7], "tail-write")? {
        return Ok(1);
    }

    // PROT_NONE in both directions.
    let protected = unsafe {
        syscall6(
            Syscall::PROTECT as usize,
            Handle::SELF_PROC.0 as usize,
            prot_base,
            PAGE,
            0, // PROT_NONE: no read, write or execute bits.
            0,
            0,
        )
    };
    if Errno::from_ret(protected).is_err() {
        println!("s895: fail protect");
        return Ok(1);
    }
    if !fault_write(&prot_page[..PAGE], "prot-none-read")? {
        return Ok(1);
    }
    if !fault_read(&good[..PAGE], &mut prot_page[..PAGE], "prot-none-write")? {
        return Ok(1);
    }

    // Invalid user range rejected before any access.
    let (invalid_reader, invalid_writer) = pipe()?;
    // SAFETY: the WRITE syscall takes scalar arguments only; the pointer is deliberately outside
    // the user window and the kernel rejects it with EFAULT.
    let invalid = unsafe { syscall3(Syscall::WRITE as usize, invalid_writer.0 as usize, 0x1, 16) };
    let invalid_ok = expect_fault(Errno::from_ret(invalid), "invalid-range");
    let _ = close(invalid_reader);
    let _ = close(invalid_writer);
    if !invalid_ok {
        return Ok(1);
    }

    // Perf verdict. S895 only asks for the aarch64 decision: the aligned copy must be at least
    // 1.25x the unaligned byte loop on the representative 64 KiB IPC cell. The x86-64 run is the
    // unchanged `rep movsb` path and its TCG timing is noisy, so it reports the ratio without a
    // timing verdict; its correctness matrix is the regression check.
    let ratio_milli = if aligned_ns == 0 {
        0
    } else {
        unaligned_ns.saturating_mul(1000) / aligned_ns
    };
    println!(
        "s895: perf aligned_ns={aligned_ns} unaligned_ns={unaligned_ns} ratio_milli={ratio_milli}"
    );

    // Cheap padding copies force the periodic kernel histogram line out after the workload.
    for _ in 0..PADDING {
        roundtrip(writer, reader, &good[..8], &mut dst_map[..8])?;
    }

    let keep = !cfg!(target_arch = "aarch64") || ratio_milli >= RATIO_MIN_MILLI;
    if !keep {
        println!("s895: fail perf ratio_milli={ratio_milli}");
        return Ok(1);
    }
    println!("s895: perf ok");
    Ok(0)
}
