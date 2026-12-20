// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The RavenBSD `kstat` utility.
//!
//! Regular queries read native observation and DTrace ring statistics without enabling probes.
//! The explicit `--selftest` entry point exercises DTrace accounting.

#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]
#![forbid(unsafe_code)]

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(target_os = "none")]
mod program {
    use core::fmt;
    use core::sync::atomic::{AtomicBool, Ordering};

    use raven_abi::errno::Errno;
    use raven_abi::types::{Timespec, clock};
    use raven_dtrace_user::Consumer;
    use raven_dtrace_user::abi::{
        CpuStats, ProbeInfo, name as probe_name, provider as probe_provider,
    };
    use raven_dtrace_user::consumer::TraceKernel;
    use raven_dtrace_user::sys::SyscallKernel;
    use raven_kstat::{
        CLI_CAPACITY, DtraceProvider, Error, KernelStats, KstatName, KstatUnit, MAX_CPUS, Metric,
        Snapshot, Text, Value, block_metrics, block_stats, format_human, format_ndjson,
        net_metrics, query, system_metrics,
    };
    use raven_rt::entry;

    entry!(main);

    const ACCURACY_CALLS: usize = 64;

    static BUSY: AtomicBool = AtomicBool::new(true);

    struct Writer;

    impl fmt::Write for Writer {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            raven_rt::print!("{text}");
            Ok(())
        }
    }

    struct FixedBuffer {
        bytes: [u8; 256],
        len: usize,
    }

    impl FixedBuffer {
        const fn new() -> Self {
            Self {
                bytes: [0; 256],
                len: 0,
            }
        }

        fn as_str(&self) -> &str {
            let bytes = self.bytes.get(..self.len).unwrap_or(&[]);
            core::str::from_utf8(bytes).unwrap_or("")
        }
    }

    impl fmt::Write for FixedBuffer {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            let end = self.len.checked_add(text.len()).ok_or(fmt::Error)?;
            if end > self.bytes.len() {
                return Err(fmt::Error);
            }
            let target = self.bytes.get_mut(self.len..end).ok_or(fmt::Error)?;
            target.copy_from_slice(text.as_bytes());
            self.len = end;
            Ok(())
        }
    }

    struct Dtrace;

    impl KernelStats for Dtrace {
        fn cpu_stats(&self, out: &mut [CpuStats]) -> Result<usize, Error> {
            SyscallKernel.stats(out).map_err(|_| Error::Kernel)
        }
    }

    fn worker(_argument: usize) {
        while BUSY.load(Ordering::Relaxed) {
            let _ = raven_rt::clock_get(clock::MONOTONIC);
        }
    }

    fn usage() {
        raven_rt::println!("usage: kstat [-p|-l|--ndjson] [-m module] [-i instance] [-n name]");
        raven_rt::println!("             [-s statistic] [-c class] [selector] [interval [count]]");
    }

    fn find_probe(consumer: &Consumer<SyscallKernel>) -> Option<u32> {
        let mut probes = [ProbeInfo::default(); 8];
        let count = consumer.list_probes(&mut probes).ok()?;
        let count = count.min(probes.len());
        let mut first = None;
        for info in probes.iter().take(count) {
            if first.is_none() {
                first = Some(info.id);
            }
            if probe_provider(info) == "syscall" && probe_name(info) == "entry" {
                return Some(info.id);
            }
        }
        first
    }

    fn timespec_ns(time: Timespec) -> u64 {
        let seconds = u64::try_from(time.tv_sec).unwrap_or(0);
        let nanoseconds = u64::try_from(time.tv_nsec).unwrap_or(0);
        seconds
            .saturating_mul(1_000_000_000)
            .saturating_add(nanoseconds)
    }

    fn main(args: raven_rt::Args) -> i32 {
        if cfg!(feature = "selftest") || args.iter().skip(1).eq(["--selftest"]) {
            return selftest();
        }
        let options = match query::parse(args.iter().skip(1)) {
            Ok(options) => options,
            Err(error) => {
                raven_rt::eprintln!("kstat: {error}");
                usage();
                return 2;
            }
        };
        if options.help {
            usage();
            return 0;
        }

        match run(&options) {
            Ok(true) => 0,
            Ok(false) => 1,
            Err(error) => {
                raven_rt::eprintln!("kstat: {}", error.description());
                2
            }
        }
    }

    fn run(options: &query::Query<'_>) -> Result<bool, Errno> {
        let mut count = 0u64;
        loop {
            if !sample(options)? {
                return Ok(false);
            }
            count = count.saturating_add(1);
            match options.interval {
                Some(seconds) if options.count != Some(count) => {
                    raven_rt::nanosleep(seconds * 1_000_000_000)?;
                }
                _ => return Ok(true),
            }
        }
    }

    fn sample(options: &query::Query<'_>) -> Result<bool, Errno> {
        let mut matched = false;
        let mut status = Ok(());
        let mut emit = |metric: &Metric<'_>| {
            if options.matches(metric) {
                matched = true;
                status = status.and_then(|()| options.write(metric, &mut Writer));
            }
        };
        if ["memory", "sched", "system"]
            .into_iter()
            .any(|name| options.wants_module(name))
        {
            system_metrics(&raven_rt::observe::system()?, &mut emit);
        }
        if options.wants_module("block")
            && let Ok(storage) = block_stats()
        {
            block_metrics(&storage, &mut emit);
        }
        if options.wants_module("net")
            && let Ok(bytes) = raven_rt::fs::read_to_vec("/proc/net/dev")
            && let Ok(text) = core::str::from_utf8(&bytes)
        {
            net_metrics(text, &mut emit);
        }
        if options.wants_module("svc") {
            service_metrics(&mut emit);
        }
        if options.wants_module("cpu") {
            cpu_metrics(&mut emit)?;
        }
        if options.wants_module("dtrace") {
            dtrace_metrics(&mut emit);
        }
        status.map_err(|_| Errno::EIO)?;
        Ok(matched)
    }

    fn cpu_metrics(mut emit: impl FnMut(&Metric<'_>)) -> Result<(), Errno> {
        for cpu in raven_rt::observe::cpus()? {
            use core::fmt::Write as _;
            let mut instance = FixedBuffer::new();
            write!(instance, "{}", cpu.index).map_err(|_| Errno::EOVERFLOW)?;
            for (statistic, value) in [
                ("user_ns", cpu.user_ns),
                ("system_ns", cpu.system_ns),
                ("idle_ns", cpu.idle_ns),
            ] {
                emit(&Metric {
                    module: "cpu",
                    instance: instance.as_str(),
                    name: "usage",
                    statistic,
                    class: "misc",
                    unit: KstatUnit::Nanoseconds,
                    value: Value::Uint64(value),
                });
            }
        }
        Ok(())
    }

    fn dtrace_metrics(mut emit: impl FnMut(&Metric<'_>)) {
        let mut dtrace = Snapshot::<CLI_CAPACITY>::new();
        if DtraceProvider::new(Dtrace).snapshot(&mut dtrace).is_ok() {
            for record in dtrace.iter() {
                emit(&Metric {
                    module: "dtrace",
                    instance: record.name().instance().as_str(),
                    name: "ring",
                    statistic: record.name().name().as_str(),
                    class: "tracing",
                    unit: record.unit(),
                    value: record.value(),
                });
            }
        }
    }

    fn service_metrics(mut emit: impl FnMut(&Metric<'_>)) {
        let Ok(entries) = raven_rt::fs::read_dir("svc:") else {
            return;
        };
        for entry in entries {
            let Ok(key) = Text::parse_name(&entry.name) else {
                continue;
            };
            let path = alloc::format!("svc:/{}", key.as_str());
            let Ok(bytes) = raven_rt::fs::read_to_vec(&path) else {
                continue;
            };
            let Ok(line) = core::str::from_utf8(&bytes) else {
                continue;
            };
            let Ok(status) = raven_ps::parse_status(line) else {
                continue;
            };
            emit(&Metric {
                module: "svc",
                instance: "0",
                name: key.as_str(),
                statistic: "restarts",
                class: "service",
                unit: KstatUnit::Count,
                value: Value::Uint32(status.restarts),
            });
        }
    }

    fn selftest() -> i32 {
        let consumer = Consumer::new(SyscallKernel);
        let Some(probe) = find_probe(&consumer) else {
            raven_rt::println!("kstat: fail no-probe");
            return 1;
        };
        if consumer.enable(probe).is_err() {
            raven_rt::println!("kstat: fail enable");
            return 1;
        }

        let mut baseline = [CpuStats::default(); MAX_CPUS];
        let base_cpus = match Dtrace.cpu_stats(&mut baseline) {
            Ok(cpus) => cpus,
            Err(_) => {
                raven_rt::println!("kstat: fail baseline");
                let _ = consumer.disable(probe);
                return 1;
            }
        };

        for _ in 0..ACCURACY_CALLS {
            let _ = raven_rt::clock_get(clock::MONOTONIC);
        }

        let mut final_stats = [CpuStats::default(); MAX_CPUS];
        let final_cpus = match Dtrace.cpu_stats(&mut final_stats) {
            Ok(cpus) => cpus,
            Err(_) => {
                raven_rt::println!("kstat: fail final");
                let _ = consumer.disable(probe);
                return 1;
            }
        };
        let cpus = base_cpus.min(final_cpus).min(MAX_CPUS);
        let mut delta = 0u64;
        for index in 0..cpus {
            let base = baseline.get(index).map(|entry| entry.produced).unwrap_or(0);
            let final_value = final_stats
                .get(index)
                .map(|entry| entry.produced)
                .unwrap_or(0);
            delta = delta.saturating_add(final_value.saturating_sub(base));
        }
        if delta < ACCURACY_CALLS as u64 {
            raven_rt::println!("kstat: fail accuracy delta={delta} min={ACCURACY_CALLS}");
            let _ = consumer.disable(probe);
            return 1;
        }
        raven_rt::println!("kstat: accuracy delta={delta} min={ACCURACY_CALLS} ok");

        match KstatName::parse("Bad Name") {
            Err(_) => raven_rt::println!("kstat: bad-name rejected"),
            Ok(_) => {
                raven_rt::println!("kstat: fail bad-name accepted");
                let _ = consumer.disable(probe);
                return 1;
            }
        }

        let start = raven_rt::clock_get(clock::MONOTONIC).unwrap_or_default();
        let provider = DtraceProvider::new(Dtrace);
        let mut snapshot = Snapshot::<CLI_CAPACITY>::new();
        if provider.snapshot(&mut snapshot).is_err() {
            raven_rt::println!("kstat: fail read");
            let _ = consumer.disable(probe);
            return 1;
        }
        let end = raven_rt::clock_get(clock::MONOTONIC).unwrap_or_default();
        let read_ns = timespec_ns(end).saturating_sub(timespec_ns(start));
        raven_rt::println!("kstat: read_ns={read_ns}");

        let mut writer = Writer;
        if format_human(&snapshot, None, &mut writer).is_err() {
            raven_rt::println!("kstat: fail format");
            let _ = consumer.disable(probe);
            return 1;
        }

        if let Some(first) = snapshot.iter().next() {
            let mut buffer = FixedBuffer::new();
            if format_ndjson(&snapshot, Some(first.name()), &mut buffer).is_ok() {
                let text = buffer.as_str().trim_end_matches('\n');
                raven_rt::println!("kstat: ndjson {text}");
            }
        }

        BUSY.store(true, Ordering::Relaxed);
        match raven_rt::thread::spawn(worker, 0, 8192) {
            Ok(thread) => {
                for _ in 0..3 {
                    let mut busy = Snapshot::<CLI_CAPACITY>::new();
                    let _ = provider.snapshot(&mut busy);
                }
                BUSY.store(false, Ordering::Relaxed);
                let _ = thread.join();
                raven_rt::println!("kstat: busy ok");
            }
            Err(_) => {
                BUSY.store(false, Ordering::Relaxed);
                raven_rt::println!("kstat: fail busy-spawn");
                let _ = consumer.disable(probe);
                return 1;
            }
        }

        let _ = consumer.disable(probe);
        raven_rt::println!("kstat: ok");
        0
    }
}

#[cfg(not(target_os = "none"))]
fn main() {
    eprintln!("kstat: this utility runs on RavenBSD");
}
