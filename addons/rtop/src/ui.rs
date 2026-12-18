// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// Adapted from SysInspect's src/ui/systop.rs (Apache-2.0): the SystemTop snapshot
// history, CPU meters, viewport process sorting and the compact display panels.
// The Raven collector and terminal capability fallback are local to this addon.

use crate::model::{Process, Snapshot, rates};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Cell, Paragraph, Row, Table, TableState},
};
use ratatui_glamour::{border::Border, color::lerp_color};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, VecDeque},
    time::Duration,
};

const HISTORY_LEN: usize = 96;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Sort {
    Cpu,
    Memory,
    Pid,
    Name,
    Network,
    Io,
}

pub(crate) struct View {
    pub(crate) ascii: bool,
    pub(crate) sort: Sort,
    pub(crate) selected: Option<(u32, u64)>,
    pub(crate) filter: String,
    pub(crate) filtering: bool,
    pub(crate) detail: bool,
    pub(crate) trace: Option<crate::trace::TraceSummary>,
    pub(crate) show_trace: bool,
    snapshot: Snapshot,
    cpu_history: BTreeMap<String, VecDeque<f32>>,
    process_cpu: BTreeMap<(u32, u64), f32>,
    process_net: BTreeMap<(u32, u64), (f64, f64)>,
    process_io: BTreeMap<(u32, u64), (f64, f64)>,
    net_rates: BTreeMap<String, (f64, f64)>,
}

impl View {
    pub(crate) fn new(ascii: bool) -> Self {
        Self {
            ascii,
            sort: Sort::Cpu,
            selected: None,
            filter: String::new(),
            filtering: false,
            detail: false,
            trace: None,
            show_trace: false,
            snapshot: Snapshot::default(),
            cpu_history: BTreeMap::new(),
            process_cpu: BTreeMap::new(),
            process_net: BTreeMap::new(),
            process_io: BTreeMap::new(),
            net_rates: BTreeMap::new(),
        }
    }

    pub(crate) fn apply(&mut self, snapshot: Snapshot, elapsed: Duration) {
        for cpu in &snapshot.cpus {
            if let Some(percent) = self
                .snapshot
                .cpus
                .iter()
                .find(|old| old.label == cpu.label)
                .and_then(|old| cpu.percent(old))
            {
                let history = self.cpu_history.entry(cpu.label.clone()).or_default();
                if history.len() == HISTORY_LEN {
                    history.pop_front();
                }
                history.push_back(percent);
            }
        }
        self.cpu_history
            .retain(|label, _| snapshot.cpus.iter().any(|cpu| cpu.label == *label));
        let old_processes: BTreeMap<_, _> = self
            .snapshot
            .processes
            .iter()
            .map(|process| (process.key(), process))
            .collect();
        self.process_cpu = snapshot
            .processes
            .iter()
            .filter_map(|process| {
                Some((
                    process.key(),
                    process.cpu_percent(old_processes.get(&process.key())?, elapsed)?,
                ))
            })
            .collect();
        self.net_rates = snapshot
            .net
            .iter()
            .filter_map(|(name, &now)| {
                Some((
                    name.clone(),
                    rates(now, *self.snapshot.net.get(name)?, elapsed)?,
                ))
            })
            .collect();
        self.process_net.clear();
        self.process_io.clear();
        for process in &snapshot.processes {
            let Some(current) = &process.io else { continue };
            let Some(previous) = old_processes
                .get(&process.key())
                .and_then(|old| old.io.as_ref())
            else {
                continue;
            };
            if let Some(rate) = rates(current.logical, previous.logical, elapsed) {
                self.process_io.insert(process.key(), rate);
            }
            if let Some((now, before)) = current.network.zip(previous.network)
                && let Some(rate) = rates(now, before, elapsed)
            {
                self.process_net.insert(process.key(), rate);
            }
        }
        self.snapshot = snapshot;
        self.select_delta(0);
    }

    fn rows(&self) -> Vec<&Process> {
        let search = self.filter.to_ascii_lowercase();
        let mut rows: Vec<_> = self
            .snapshot
            .processes
            .iter()
            .filter(|row| {
                search.is_empty()
                    || row.command.to_ascii_lowercase().contains(&search)
                    || row.pid.to_string().contains(&search)
            })
            .collect();
        rows.sort_by(|a, b| {
            let order = match self.sort {
                Sort::Cpu => self
                    .process_cpu
                    .get(&b.key())
                    .partial_cmp(&self.process_cpu.get(&a.key()))
                    .unwrap_or(Ordering::Equal),
                Sort::Memory => b.resident_pages.cmp(&a.resident_pages),
                Sort::Pid => a.pid.cmp(&b.pid),
                Sort::Name => a.command.cmp(&b.command),
                Sort::Network => compare_rates(&self.process_net, a, b),
                Sort::Io => compare_rates(&self.process_io, a, b),
            };
            order.then_with(|| a.pid.cmp(&b.pid))
        });
        rows
    }

    pub(crate) fn select_delta(&mut self, delta: isize) {
        let rows = self.rows();
        let index = rows
            .iter()
            .position(|row| Some(row.key()) == self.selected)
            .unwrap_or(0);
        let index = index
            .saturating_add_signed(delta)
            .min(rows.len().saturating_sub(1));
        self.selected = rows.get(index).map(|row| row.key());
    }
}

pub(crate) fn render(frame: &mut Frame<'_>, view: &View) {
    let area = frame.area();
    let [overview, resources, tasks, footer] = Layout::vertical([
        Constraint::Length(3),
        Constraint::Length(5),
        Constraint::Min(3),
        Constraint::Length(1),
    ])
    .areas(area);
    let mut title = vec![Span::styled(
        " Raven Monitor  ",
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    )];
    title.push(Span::raw(view.snapshot.load.map_or_else(
        || "load n/a".to_owned(),
        |v| format!("load {:.2} {:.2} {:.2}", v[0], v[1], v[2]),
    )));
    if let Some(uptime) = view.snapshot.uptime {
        title.push(Span::raw(format!(
            "  up {}h {:02}m",
            uptime / 3600,
            uptime / 60 % 60
        )));
    }
    frame.render_widget(
        Paragraph::new(Line::from(title)).block(panel("System", view.ascii)),
        overview,
    );

    let [cpu_area, resource_area] =
        Layout::horizontal([Constraint::Percentage(54), Constraint::Percentage(46)])
            .areas(resources);
    cpu_panel(frame, cpu_area, view);
    let mem = view.snapshot.memory.map_or_else(
        || "RAM  n/a".to_owned(),
        |(total, free)| {
            format!(
                "RAM  {} / {}",
                bytes(total.saturating_sub(free)),
                bytes(total)
            )
        },
    );
    let disk = view.snapshot.root_disk.map_or_else(
        || "Disk /  n/a".to_owned(),
        |(size, used)| format!("Disk /  {} / {}", bytes(used), bytes(size)),
    );
    let mut resource_lines = vec![Line::raw(mem), Line::raw(disk)];
    for (name, (rx, tx)) in view.net_rates.iter().take(1) {
        resource_lines.push(Line::raw(format!(
            "{} RX {}/s TX {}/s",
            clean(name, view.ascii),
            byte_value(*rx),
            byte_value(*tx)
        )));
    }
    if view.net_rates.is_empty() {
        resource_lines.push(Line::raw("Network  n/a"));
    }
    frame.render_widget(
        Paragraph::new(resource_lines).block(panel("Resources", view.ascii)),
        resource_area,
    );

    let rows = view.rows();
    if view.show_trace
        && let Some(trace) = &view.trace
    {
        let lines = trace.rows.iter().map(|row| {
            Line::raw(format!(
                "{:>7}  {:#04x}  {:>5}  {:>5}  {:>9.2}  {:>9.2}",
                row.pid,
                row.syscall,
                row.completed,
                row.errors,
                row.total_ns as f64 / row.completed as f64 / 1000.0,
                row.max_ns as f64 / 1000.0,
            ))
        });
        let lines: Vec<_> = std::iter::once(Line::raw(
            "    PID  CALL  COUNT  ERROR     AVG us     MAX us",
        ))
        .chain(lines)
        .take(usize::from(tasks.height.saturating_sub(2)))
        .collect();
        let title = format!("Recorded DTrace ({:?})", trace.health);
        frame.render_widget(
            Paragraph::new(lines).block(panel(&title, view.ascii)),
            tasks,
        );
    } else if view.detail
        && let Some(process) = rows.iter().find(|row| Some(row.key()) == view.selected)
    {
        let state = format!(
            "PID {}  PPID {}  {}  threads {}",
            process.pid, process.parent, process.state, process.threads
        );
        let mut lines = vec![
            Line::raw(clean(&process.command, view.ascii)),
            Line::raw(state),
            Line::raw(format!(
                "RSS {}  VSZ {}",
                bytes(process.resident_pages.saturating_mul(4096)),
                bytes(process.virtual_bytes)
            )),
            Line::raw(format!(
                "Faults: {} minor / {} major",
                process.minor_faults, process.major_faults
            )),
        ];
        if let Some(io) = &process.io {
            lines.push(Line::raw(format!(
                "Logical I/O: read {} / written {}",
                bytes(io.logical.0),
                bytes(io.logical.1)
            )));
            if let Some((rx, tx)) = io.network {
                lines.push(Line::raw(format!(
                    "Socket payload: received {} / sent {}",
                    bytes(rx),
                    bytes(tx)
                )));
            }
        }
        frame.render_widget(
            Paragraph::new(lines).block(panel("Process details", view.ascii)),
            tasks,
        );
    } else {
        let selected = rows.iter().position(|row| Some(row.key()) == view.selected);
        let rate_table = match view.sort {
            Sort::Network => Some((
                &view.process_net,
                "RX/s",
                "TX/s",
                "TCP/UDP payload by process",
            )),
            Sort::Io => Some((
                &view.process_io,
                "READ/s",
                "WRITE/s",
                "Logical I/O by process",
            )),
            _ => None,
        };
        let rows = rows.into_iter().map(|row| {
            if let Some((rates, ..)) = rate_table {
                let (read, write) = rates.get(&row.key()).map_or_else(
                    || ("--".to_owned(), "--".to_owned()),
                    |&(read, write)| (byte_value(read), byte_value(write)),
                );
                return Row::new([
                    Cell::from(row.pid.to_string()),
                    Cell::from(row.state.to_string()),
                    Cell::from(read),
                    Cell::from(write),
                    Cell::from(clean(&row.command, view.ascii)),
                ]);
            }
            let cpu = view
                .process_cpu
                .get(&row.key())
                .map_or_else(|| "--".to_owned(), |value| format!("{value:.1}"));
            Row::new([
                Cell::from(row.pid.to_string()),
                Cell::from(row.state.to_string()),
                Cell::from(cpu),
                Cell::from(bytes(row.resident_pages.saturating_mul(4096))),
                Cell::from(clean(&row.command, view.ascii)),
            ])
        });
        let (first, second, title, first_width) = rate_table.map_or(
            ("%CPU", "RSS", "Processes", 7),
            |(_, first, second, title)| (first, second, title, 10),
        );
        let table = Table::new(
            rows,
            [
                Constraint::Length(7),
                Constraint::Length(2),
                Constraint::Length(first_width),
                Constraint::Length(10),
                Constraint::Min(4),
            ],
        )
        .header(
            Row::new(["PID", "S", first, second, "COMMAND"])
                .style(Style::default().fg(Color::Cyan)),
        )
        .row_highlight_style(Style::default().bg(Color::DarkGray).fg(Color::White))
        .block(panel(title, view.ascii));
        frame.render_stateful_widget(
            table,
            tasks,
            &mut TableState::default().with_selected(selected),
        );
    }
    let hints = if view.filtering {
        format!(
            "/{}  Enter apply, Esc clear",
            clean(&view.filter, view.ascii)
        )
    } else {
        if view.trace.is_some() {
            "q quit  / filter  c CPU  m RAM  x net  i I/O  t trace  Enter details".to_owned()
        } else {
            "q quit  / filter  c CPU  m RAM  x network  i I/O  p PID  n name  Enter details"
                .to_owned()
        }
    };
    frame.render_widget(Paragraph::new(hints), footer);
}

fn compare_rates(rates: &BTreeMap<(u32, u64), (f64, f64)>, a: &Process, b: &Process) -> Ordering {
    let total = |process: &Process| rates.get(&process.key()).map(|&(read, write)| read + write);
    total(b).partial_cmp(&total(a)).unwrap_or(Ordering::Equal)
}

fn cpu_panel(frame: &mut Frame<'_>, area: Rect, view: &View) {
    let mut lines = Vec::new();
    let mut cores = Vec::new();
    for (label, history) in &view.cpu_history {
        let Some(&value) = history.back() else {
            continue;
        };
        if label == "cpu" {
            let bar = lerp_color(Color::Green, Color::Red, value.clamp(0.0, 100.0) / 100.0);
            let history_width = usize::from(area.width.saturating_sub(15));
            let history = history
                .iter()
                .skip(history.len().saturating_sub(history_width))
                .map(|&sample| {
                    let glyphs = if view.ascii {
                        " .:-=+*#@"
                    } else {
                        " ▁▂▃▄▅▆▇█"
                    };
                    glyphs
                        .chars()
                        .nth((sample.clamp(0.0, 100.0) * 0.08) as usize)
                        .unwrap_or(' ')
                })
                .collect::<String>();
            lines.push(Line::from(vec![
                Span::raw(format!("{value:5.1}% ")),
                Span::styled(history, Style::default().fg(bar)),
            ]));
        } else {
            cores.push(format!("{}:{value:3.0}%", label.trim_start_matches("cpu")));
        }
    }
    if lines.is_empty() {
        lines.push(Line::raw("CPU sampling..."));
    }
    let columns = usize::from(area.width.saturating_sub(2) / 9).max(1);
    lines.extend(
        cores
            .chunks(columns)
            .take(2)
            .map(|row| Line::raw(row.join(" "))),
    );
    frame.render_widget(Paragraph::new(lines).block(panel("CPU", view.ascii)), area);
}

fn panel(title: &str, ascii: bool) -> Block<'_> {
    let border = if ascii {
        Border::ascii()
    } else {
        Border::rounded()
    };
    Block::new()
        .title(format!(" {title} "))
        .borders(Borders::ALL)
        .border_set(border.into_border_set())
}

fn clean(value: &str, ascii: bool) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_control() || (ascii && !ch.is_ascii()) {
                '?'
            } else {
                ch
            }
        })
        .collect()
}

fn bytes(count: u64) -> String {
    byte_value(count as f64)
}

fn byte_value(mut value: f64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    for (i, unit) in UNITS.iter().enumerate() {
        if value < 1024.0 || i == UNITS.len() - 1 {
            return format!("{value:.1} {unit}");
        }
        value /= 1024.0;
    }
    unreachable!()
}
