// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read},
    path::Path,
    time::Duration,
};

#[derive(Clone, Debug)]
pub(crate) struct Cpu {
    pub(crate) label: String,
    busy: u64,
    total: u64,
}

impl Cpu {
    pub(crate) fn parse(line: &str) -> Option<Self> {
        let mut words = line.split_whitespace();
        let label = words.next()?;
        let suffix = label.strip_prefix("cpu")?;
        if !suffix.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let times: Vec<u64> = words
            .take(8)
            .map(str::parse)
            .collect::<Result<_, _>>()
            .ok()?;
        let total: u64 = times.iter().copied().try_fold(0u64, u64::checked_add)?;
        let idle = times
            .get(3)?
            .checked_add(times.get(4).copied().unwrap_or(0))?;
        Some(Self {
            label: label.to_owned(),
            busy: total.checked_sub(idle)?,
            total,
        })
    }

    pub(crate) fn percent(&self, before: &Self) -> Option<f32> {
        let total = self.total.checked_sub(before.total)?;
        let busy = self.busy.checked_sub(before.busy)?;
        (total != 0 && busy <= total).then(|| (busy as f64 * 100.0 / total as f64) as f32)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Process {
    pub(crate) pid: u32,
    pub(crate) command: String,
    pub(crate) state: char,
    pub(crate) parent: u32,
    pub(crate) start: u64,
    pub(crate) cpu: u64,
    pub(crate) resident_pages: u64,
    pub(crate) virtual_bytes: u64,
    pub(crate) threads: u32,
    pub(crate) minor_faults: u64,
    pub(crate) major_faults: u64,
    pub(crate) io: Option<Io>,
}

#[derive(Clone, Debug)]
pub(crate) struct Io {
    pub(crate) logical: (u64, u64),
    pub(crate) network: Option<(u64, u64)>,
}

impl Io {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let fields: BTreeMap<_, _> = text
            .lines()
            .filter_map(|line| {
                let (key, value) = line.split_once(':')?;
                Some((key, value.trim().parse::<u64>().ok()?))
            })
            .collect();
        let network = fields
            .get("net_rx_bytes")
            .copied()
            .zip(fields.get("net_tx_bytes").copied());
        Some(Self {
            logical: (*fields.get("rchar")?, *fields.get("wchar")?),
            network,
        })
    }
}

pub(crate) fn rates(
    current: (u64, u64),
    previous: (u64, u64),
    elapsed: Duration,
) -> Option<(f64, f64)> {
    let seconds = elapsed.as_secs_f64();
    if seconds == 0.0 {
        return None;
    }
    Some((
        current.0.checked_sub(previous.0)? as f64 / seconds,
        current.1.checked_sub(previous.1)? as f64 / seconds,
    ))
}

impl Process {
    pub(crate) fn parse(line: &str) -> Option<Self> {
        let (pid, rest) = line.split_once(" (")?;
        let (command, rest) = rest.rsplit_once(") ")?;
        let cols: Vec<_> = rest.split_whitespace().collect();
        Some(Self {
            pid: pid.parse().ok()?,
            command: command
                .chars()
                .map(|ch| if ch.is_control() { '?' } else { ch })
                .collect(),
            state: cols.first()?.chars().next()?,
            parent: cols.get(1)?.parse().ok()?,
            start: cols.get(19)?.parse().ok()?,
            cpu: cols
                .get(11)?
                .parse::<u64>()
                .ok()?
                .checked_add(cols.get(12)?.parse().ok()?)?,
            resident_pages: cols.get(21)?.parse().ok()?,
            virtual_bytes: cols.get(20)?.parse().ok()?,
            threads: cols.get(17)?.parse().ok()?,
            minor_faults: cols.get(7)?.parse().ok()?,
            major_faults: cols.get(9)?.parse().ok()?,
            io: None,
        })
    }

    pub(crate) fn key(&self) -> (u32, u64) {
        (self.pid, self.start)
    }

    pub(crate) fn cpu_percent(&self, before: &Self, interval: Duration) -> Option<f32> {
        if self.key() != before.key() || interval.is_zero() {
            return None;
        }
        let ticks = self.cpu.checked_sub(before.cpu)?;
        // Linux-compatible procfs time uses USER_HZ=100 (Raven's libc CLK_TCK).
        Some((ticks as f64 / interval.as_secs_f64()) as f32)
    }
}

#[derive(Default)]
pub(crate) struct Snapshot {
    pub(crate) cpus: Vec<Cpu>,
    pub(crate) processes: Vec<Process>,
    pub(crate) memory: Option<(u64, u64)>,
    pub(crate) load: Option<[f32; 3]>,
    pub(crate) uptime: Option<u64>,
    pub(crate) net: BTreeMap<String, (u64, u64)>,
    pub(crate) root_disk: Option<(u64, u64)>,
}

fn root_capacity() -> Option<(u64, u64)> {
    let mut info = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `/` is NUL terminated; libc fills the writable record on success.
    let status = unsafe { libc::statvfs(c"/".as_ptr(), info.as_mut_ptr()) };
    if status != 0 {
        return None;
    }
    // SAFETY: statvfs returned success.
    let info = unsafe { info.assume_init() };
    let block_size = info.f_frsize;
    let used_blocks = info.f_blocks.saturating_sub(info.f_bfree);
    Some((
        info.f_blocks.checked_mul(block_size)?,
        used_blocks.checked_mul(block_size)?,
    ))
}

fn parse_processes(text: &str) -> Vec<Process> {
    text.lines()
        .filter_map(|line| {
            let (stat, io) = line.split_once('\t')?;
            let mut process = Process::parse(stat)?;
            process.io = parse_batch_io(io);
            Some(process)
        })
        .collect()
}

fn processes(root: &Path) -> io::Result<Vec<Process>> {
    match fs::read_to_string(root.join("processes")) {
        Ok(text) => return Ok(parse_processes(&text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    // Older RavenBSD images and Linux only expose the per-process files.
    let mut processes = Vec::new();
    for item in fs::read_dir(root)?.flatten() {
        let name = item.file_name();
        let Some(pid) = name.to_str().and_then(|name| name.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(line) = fs::read_to_string(item.path().join("stat")) else {
            continue;
        };
        if let Some(mut process) = Process::parse(&line).filter(|row| row.pid == pid) {
            process.io = fs::read_to_string(item.path().join("io"))
                .ok()
                .and_then(|text| Io::parse(&text));
            processes.push(process);
        }
    }
    Ok(processes)
}

fn parse_batch_io(io: &str) -> Option<Io> {
    let mut fields = io.split_whitespace();
    let mut counter = || fields.next()?.parse().ok();
    Some(Io {
        logical: (counter()?, counter()?),
        network: Some((counter()?, counter()?)),
    })
}

pub(crate) fn snapshot(root: &Path) -> io::Result<Snapshot> {
    sample(root, &mut String::new())
}

pub(crate) fn sample(root: &Path, buffer: &mut String) -> io::Result<Snapshot> {
    match fs::File::open(root.join("snapshot-v1")) {
        Ok(mut file) => {
            // Proc files have size zero. Reuse space across frames rather
            // than growing from tiny probes on every read. Read through EOF.
            if buffer.capacity() > 64 * 1024 {
                *buffer = String::new();
            }
            buffer.clear();
            buffer.reserve(8192);
            file.read_to_string(buffer)?;
            let mut parts = buffer.split('\0');
            let mut next = || parts.next().ok_or(io::ErrorKind::InvalidData);
            let (stat, mem, load, up, net, rows) =
                (next()?, next()?, next()?, next()?, next()?, next()?);
            if parts.next().is_some() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok(parse_snapshot(
                Some(stat),
                Some(mem),
                Some(load),
                Some(up),
                Some(net),
                parse_processes(rows),
            ))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let read = |name| fs::read_to_string(root.join(name)).ok();
            Ok(parse_snapshot(
                read("stat").as_deref(),
                read("meminfo").as_deref(),
                read("loadavg").as_deref(),
                read("uptime").as_deref(),
                read("net/dev").as_deref(),
                processes(root)?,
            ))
        }
        Err(e) => Err(e),
    }
}

fn parse_snapshot(
    stat: Option<&str>,
    mem: Option<&str>,
    load: Option<&str>,
    up: Option<&str>,
    net: Option<&str>,
    processes: Vec<Process>,
) -> Snapshot {
    let cpus = stat
        .map(|text| text.lines().filter_map(Cpu::parse).collect())
        .unwrap_or_default();
    let memory = mem.and_then(|text| {
        let get = |key| {
            text.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                if name == key {
                    value
                        .split_whitespace()
                        .next()?
                        .parse::<u64>()
                        .ok()?
                        .checked_mul(1024)
                } else {
                    None
                }
            })
        };
        Some((
            get("MemTotal")?,
            get("MemAvailable").or_else(|| get("MemFree"))?,
        ))
    });
    let load = load.and_then(|line| {
        let mut times = line.split_whitespace().map(str::parse);
        Some([
            times.next()?.ok()?,
            times.next()?.ok()?,
            times.next()?.ok()?,
        ])
    });
    let uptime = up.and_then(|line| {
        line.split_whitespace()
            .next()?
            .split('.')
            .next()?
            .parse()
            .ok()
    });
    let net = net.map_or_else(BTreeMap::new, |text| {
        text.lines()
            .filter_map(|line| {
                let (name, counters) = line.split_once(':')?;
                let mut counters = counters.split_whitespace();
                let rx = counters.next()?.parse().ok()?;
                let tx = counters.nth(7)?.parse().ok()?;
                Some((name.trim().to_owned(), (rx, tx)))
            })
            .collect()
    });
    Snapshot {
        cpus,
        processes,
        memory,
        load,
        uptime,
        net,
        root_disk: root_capacity(),
    }
}
