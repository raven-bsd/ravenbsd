// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use std::{collections::BTreeMap, fs, io, path::Path, time::Duration};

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
}

pub(crate) fn snapshot(root: &Path) -> io::Result<Snapshot> {
    let cpus = fs::read_to_string(root.join("stat"))
        .map(|text| text.lines().filter_map(Cpu::parse).collect())
        .unwrap_or_default();
    let mut processes = Vec::new();
    for item in fs::read_dir(root)?.flatten() {
        let name = item.file_name();
        let Some(pid) = name.to_str().and_then(|name| name.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(line) = fs::read_to_string(item.path().join("stat")) else {
            continue;
        };
        if let Some(process) = Process::parse(&line).filter(|row| row.pid == pid) {
            processes.push(process);
        }
    }
    let memory = fs::read_to_string(root.join("meminfo"))
        .ok()
        .and_then(|text| {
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
    let load = fs::read_to_string(root.join("loadavg"))
        .ok()
        .and_then(|line| {
            let mut times = line.split_whitespace().map(str::parse);
            Some([
                times.next()?.ok()?,
                times.next()?.ok()?,
                times.next()?.ok()?,
            ])
        });
    let uptime = fs::read_to_string(root.join("uptime"))
        .ok()
        .and_then(|line| {
            line.split_whitespace()
                .next()?
                .split('.')
                .next()?
                .parse()
                .ok()
        });
    let net = fs::read_to_string(root.join("net/dev"))
        .ok()
        .map_or_else(BTreeMap::new, |text| {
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
    Ok(Snapshot {
        cpus,
        processes,
        memory,
        load,
        uptime,
        net,
    })
}
