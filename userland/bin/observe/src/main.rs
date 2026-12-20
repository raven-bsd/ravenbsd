// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Small, read-only resource inspection commands sharing RavenBSD observation snapshots.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(target_os = "none")]
mod program {
    use alloc::format;
    use raven_abi::errno::Errno;
    use raven_kstat::{BlockStats, block_stats, cpu_percentages, cpu_totals, used_memory};
    use raven_rt::{entry, observe};

    entry!(main);

    fn main(args: raven_rt::Args) -> i32 {
        let name = args.get(0).unwrap_or("").rsplit('/').next().unwrap_or("");
        let mut operands = args.iter().skip(1);
        let first = operands.next();
        let second = operands.next();
        if first == Some("--help") || operands.next().is_some() {
            usage(name);
            return if first == Some("--help") { 0 } else { 2 };
        }
        let result = match (name, first, second) {
            ("free", None, None) => free(),
            ("vmstat" | "iostat", interval, count) => {
                let Some((interval, count)) = sample_args(interval, count) else {
                    usage(name);
                    return 2;
                };
                if name == "vmstat" {
                    vmstat(interval, count)
                } else {
                    iostat(interval, count)
                }
            }
            ("procstat", Some(pid), None) => {
                let Some(pid) = pid.parse::<u32>().ok().filter(|pid| *pid != 0) else {
                    usage(name);
                    return 2;
                };
                procstat(pid)
            }
            _ => {
                usage(name);
                return 2;
            }
        };
        match result {
            Ok(()) => 0,
            Err(error) => {
                raven_rt::eprintln!("{name}: {}", error.description());
                1
            }
        }
    }

    fn usage(name: &str) {
        match name {
            "free" => raven_rt::println!("usage: free"),
            "vmstat" | "iostat" => raven_rt::println!("usage: {name} [interval [count]]"),
            "procstat" => raven_rt::println!("usage: procstat pid"),
            _ => raven_rt::eprintln!("invoke as free, vmstat, iostat or procstat"),
        }
    }

    fn sample_args(interval: Option<&str>, count: Option<&str>) -> Option<(u64, u64)> {
        let Some(interval) = interval else {
            return Some((0, 1));
        };
        let nanos = interval.parse::<u64>().ok()?.checked_mul(1_000_000_000)?;
        let count = match count {
            Some(count) => count.parse::<u64>().ok()?,
            None => u64::MAX,
        };
        (nanos != 0 && count != 0).then_some((nanos, count))
    }

    fn free() -> Result<(), Errno> {
        let memory = observe::system()?;
        raven_rt::println!("{:>19} {:>12} {:>12}", "total", "used", "free");
        raven_rt::println!(
            "KiB {:>15} {:>12} {:>12}",
            memory.total_memory_bytes / 1024,
            used_memory(&memory) / 1024,
            memory.free_memory_bytes / 1024
        );
        Ok(())
    }

    fn vmstat(interval: u64, count: u64) -> Result<(), Errno> {
        raven_rt::println!("run live     free-KiB   us%   sy%   id%");
        let mut previous = [0; 3];
        for sample in 0..count {
            if sample != 0 {
                raven_rt::nanosleep(interval)?;
            }
            let system = observe::system()?;
            let current = cpu_totals(&observe::cpus()?);
            let cpu = cpu_percentages(previous, current);
            let usage = cpu.map_or_else(
                || format!("{:>5} {:>5} {:>5}", "-", "-", "-"),
                |[user, kernel, idle]| format!("{user:>5} {kernel:>5} {idle:>5}"),
            );
            raven_rt::println!(
                "{:>3} {:>4} {:>12} {usage}",
                system.runnable_threads,
                system.live_threads,
                system.free_memory_bytes / 1024,
            );
            previous = current;
        }
        Ok(())
    }

    fn iostat(interval: u64, count: u64) -> Result<(), Errno> {
        raven_rt::println!("device    reads   writes     read-B    write-B   errors");
        let mut previous = BlockStats::default();
        for sample in 0..count {
            if sample != 0 {
                raven_rt::nanosleep(interval)?;
            }
            let current = block_stats()?;
            let delta = [
                (current.reads, previous.reads),
                (current.writes, previous.writes),
                (current.read_bytes, previous.read_bytes),
                (current.write_bytes, previous.write_bytes),
                (current.errors, previous.errors),
            ]
            .map(|(new, old)| new.checked_sub(old));
            if let [
                Some(read),
                Some(write),
                Some(read_bytes),
                Some(write_bytes),
                Some(errors),
            ] = delta
            {
                raven_rt::println!(
                    "block0 {read:>8} {write:>8} {read_bytes:>10} {write_bytes:>10} {errors:>8}"
                );
            } else {
                raven_rt::println!("block0        -        -          -          -        -");
            }
            previous = current;
        }
        Ok(())
    }

    fn procstat(pid: u32) -> Result<(), Errno> {
        let status = raven_rt::fs::read_to_vec(&format!("/proc/{pid}/status"))?;
        raven_rt::write_stdout(&status)?;
        let io = observe::io(pid)?;
        raven_rt::println!(
            "read_bytes: {}\nwrite_bytes: {}\nread_calls: {}\nwrite_calls: {}",
            io.read_bytes,
            io.write_bytes,
            io.read_calls,
            io.write_calls
        );
        raven_rt::println!(
            "net_rx_bytes: {}\nnet_tx_bytes: {}",
            io.net_rx_bytes,
            io.net_tx_bytes
        );
        Ok(())
    }
}

#[cfg(not(target_os = "none"))]
fn main() {}
