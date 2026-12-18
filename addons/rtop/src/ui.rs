// SPDX-License-Identifier: Apache-2.0
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// Adapted from SysInspect f8fb6a70, src/ui/{systop,title,wgt,palette}.rs
// (Apache-2.0). The layout, decorations and charts use the donor's presentation;
// data comes from Raven's local snapshot rather than a SysInspect minion.

use crate::{
    model::{Process, Snapshot, rates},
    theme::{DashboardTheme, gradient},
};
use ratatui::{
    Frame,
    buffer::Buffer,
    layout::{Position, Rect},
    style::{Color, Modifier, Style},
    widgets::{Block, Borders, Scrollbar, ScrollbarState, StatefulWidget, Widget},
};
use ratatui_glamour::{border::Border, color::indexed_to_rgb};
use std::{
    cell::Cell,
    cmp::Ordering,
    collections::{BTreeMap, VecDeque},
    time::Duration,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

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

type ProcessKey = (u32, u64);
type Rates = (f64, f64);

#[derive(Default)]
struct NetworkHistory {
    samples: VecDeque<Rates>,
    totals: (u64, u64),
    peak: f64,
}

pub(crate) struct View {
    ascii: bool,
    theme: DashboardTheme,
    pub(crate) sort: Sort,
    ascending: bool,
    selected: Option<ProcessKey>,
    pub(crate) filter: String,
    pub(crate) filtering: bool,
    pub(crate) detail: bool,
    pub(crate) trace: Option<crate::trace::TraceSummary>,
    pub(crate) show_trace: bool,
    pub(crate) line_chart: bool,
    host: String,
    snapshot: Snapshot,
    cpu_history: BTreeMap<String, VecDeque<f32>>,
    process_cpu: BTreeMap<ProcessKey, f32>,
    process_net: BTreeMap<ProcessKey, Rates>,
    process_io: BTreeMap<ProcessKey, Rates>,
    net: BTreeMap<String, NetworkHistory>,
    scroll: Cell<usize>,
}

impl View {
    pub(crate) fn new(ascii: bool, theme: DashboardTheme) -> Self {
        Self {
            ascii,
            theme,
            sort: Sort::Cpu,
            ascending: false,
            selected: None,
            filter: String::new(),
            filtering: false,
            detail: false,
            trace: None,
            show_trace: false,
            line_chart: false,
            host: std::fs::read_to_string("/etc/hostname")
                .ok()
                .map(|name| name.trim().to_owned())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| "RavenBSD".to_owned()),
            snapshot: Snapshot::default(),
            cpu_history: BTreeMap::new(),
            process_cpu: BTreeMap::new(),
            process_net: BTreeMap::new(),
            process_io: BTreeMap::new(),
            net: BTreeMap::new(),
            scroll: Cell::new(0),
        }
    }

    pub(crate) fn apply(&mut self, snapshot: Snapshot, elapsed: Duration) {
        self.cpu_history
            .retain(|label, _| snapshot.cpus.iter().any(|cpu| cpu.label == *label));
        for cpu in &snapshot.cpus {
            if let Some(percent) = self
                .snapshot
                .cpus
                .iter()
                .find(|old| old.label == cpu.label)
                .and_then(|old| cpu.percent(old))
            {
                push_sample(
                    self.cpu_history.entry(cpu.label.clone()).or_default(),
                    percent,
                );
            }
        }
        self.net.retain(|name, _| snapshot.net.contains_key(name));
        for (name, &totals) in &snapshot.net {
            let history = self.net.entry(name.clone()).or_default();
            if let Some(sample) = self
                .snapshot
                .net
                .get(name)
                .and_then(|&old| rates(totals, old, elapsed))
            {
                history.peak = history.peak.max(sample.0).max(sample.1);
                push_sample(&mut history.samples, sample);
            }
            history.totals = totals;
        }
        let old_processes: BTreeMap<_, _> = self
            .snapshot
            .processes
            .iter()
            .map(|p| (p.key(), p))
            .collect();
        self.process_cpu.clear();
        self.process_net.clear();
        self.process_io.clear();
        for process in &snapshot.processes {
            let key = process.key();
            let Some(old) = old_processes.get(&key) else {
                continue;
            };
            if let Some(rate) = process.cpu_percent(old, elapsed) {
                self.process_cpu.insert(key, rate);
            }
            if let (Some(now), Some(old)) = (&process.io, &old.io) {
                if let Some(rate) = rates(now.logical, old.logical, elapsed) {
                    self.process_io.insert(key, rate);
                }
                if let Some(rate) = now
                    .network
                    .zip(old.network)
                    .and_then(|(now, old)| rates(now, old, elapsed))
                {
                    self.process_net.insert(key, rate);
                }
            }
        }
        self.snapshot = snapshot;
        self.select_delta(0);
    }

    pub(crate) fn sort_by(&mut self, sort: Sort) {
        self.ascending = if self.sort == sort {
            !self.ascending
        } else {
            matches!(sort, Sort::Pid | Sort::Name)
        };
        self.sort = sort;
        self.selected = None;
        self.scroll.set(0);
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
                Sort::Pid => b.pid.cmp(&a.pid),
                Sort::Name => b.command.cmp(&a.command),
                Sort::Network => compare_rates(&self.process_net, a, b),
                Sort::Io => compare_rates(&self.process_io, a, b),
            };
            let order = if self.ascending {
                order.reverse()
            } else {
                order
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

    fn glyph(&self, unicode: &'static str, ascii: &'static str) -> &'static str {
        if self.ascii { ascii } else { unicode }
    }
}

fn push_sample<T>(history: &mut VecDeque<T>, value: T) {
    if history.len() == HISTORY_LEN {
        history.pop_front();
    }
    history.push_back(value);
}

fn compare_rates(rates: &BTreeMap<ProcessKey, Rates>, a: &Process, b: &Process) -> Ordering {
    let total = |process: &Process| rates.get(&process.key()).map(|&(read, write)| read + write);
    total(b).partial_cmp(&total(a)).unwrap_or(Ordering::Equal)
}

pub(crate) fn render(frame: &mut Frame<'_>, view: &View) {
    let parent = frame.area();
    if parent.is_empty() {
        return;
    }
    let theme = view.theme;
    let buf = frame.buffer_mut();
    Block::new()
        .style(Style::new().bg(theme.background))
        .render(parent, buf);

    // The donor's popup keeps a margin when the terminal can fit the full layout.
    // On small consoles use the real grid instead of imposing a minimum popup size.
    let width = if parent.width >= 120 {
        (parent.width - 6).min(164)
    } else {
        parent.width
    };
    let height = if parent.height >= 28 {
        parent.height - 4
    } else {
        parent.height
    };
    let canvas = Rect::new(
        parent.x + (parent.width - width) / 2,
        parent.y + (parent.height - height) / 2,
        width,
        height,
    );
    // The donor offsets the shadow by two columns and one row.
    let shadow = Style::new().fg(theme.surface).bg(theme.shadow);
    buf.set_style(
        Rect::new(canvas.x.saturating_add(2), canvas.bottom(), canvas.width, 1)
            .intersection(parent),
        shadow,
    );
    buf.set_style(
        Rect::new(canvas.right(), canvas.y.saturating_add(1), 2, canvas.height)
            .intersection(parent),
        shadow,
    );
    let border = if view.ascii {
        Border::ascii()
    } else {
        Border::rounded()
    };
    let block = Block::new()
        .borders(Borders::ALL)
        .border_set(border.into_border_set())
        .border_style(Style::new().fg(theme.processing[2]))
        .style(Style::new().fg(theme.fg).bg(theme.surface));
    let body = block.inner(canvas);
    block.render(canvas, buf);
    render_title(buf, canvas, view);
    if body.width < 18 || body.height < 3 {
        return;
    }
    let hints = if view.filtering {
        format!(
            " /{}  Enter apply · Esc clear ",
            clean(&view.filter, view.ascii)
        )
    } else {
        let trace = if view.trace.is_some() {
            "  t trace"
        } else {
            ""
        };
        format!(" q quit  / filter  c CPU  m RAM  x net  i I/O  g graph{trace}  Enter details ")
    };
    put(
        buf,
        body.x,
        body.bottom() - 1,
        body.width,
        &clean(&hints, view.ascii),
        Style::new().fg(theme.muted),
    );
    let body = Rect {
        height: body.height - 1,
        ..body
    };
    if body.width < 68 || body.height < 11 {
        render_tasks(buf, body, view);
        return;
    }
    let core_count = view.snapshot.cpus.len().saturating_sub(1).max(1);
    let max_cpu_h = body.height.saturating_sub(8).max(5);
    let cpu_h = (5..max_cpu_h)
        .find(|&height| {
            let (columns, width) = core_layout(core_count, body.width, height - 2);
            columns.saturating_mul(width) <= body.width / 2
        })
        .unwrap_or(max_cpu_h);
    let (cpu, lower) = split_top(body, cpu_h);
    render_cpu(buf, cpu, view);
    let left_w = (lower.width * 43 / 100).clamp(28, lower.width - 31);
    let left = Rect {
        width: left_w,
        ..lower
    };
    let right = Rect::new(left.right(), lower.y, lower.width - left_w, lower.height);
    let (mem, rest) = split_top(left, 4);
    let (disks, net) = split_top(rest, if rest.height < 9 { 3 } else { 4 });
    render_memory(buf, mem, view);
    render_disk(buf, disks, view);
    render_network(buf, net, view);
    render_tasks(buf, right, view);
}

fn split_top(area: Rect, height: u16) -> (Rect, Rect) {
    let height = height.min(area.height);
    (
        Rect { height, ..area },
        Rect {
            y: area.y + height,
            height: area.height - height,
            ..area
        },
    )
}

fn inset(area: Rect) -> Rect {
    Rect::new(
        area.x + 1,
        area.y,
        area.width.saturating_sub(2),
        area.height,
    )
}

fn put(buf: &mut Buffer, x: u16, y: u16, width: u16, value: &str, style: Style) -> u16 {
    if width == 0 || !buf.area.contains(Position::new(x, y)) {
        return 0;
    }
    let (end, _) = buf.set_stringn(x, y, value, usize::from(width), style);
    end - x
}

fn title_gradient(from: Color, to: Color, t: f32) -> Color {
    if t == 0.0 {
        return from;
    }
    if t == 1.0 {
        return to;
    }
    let mixed = gradient(from, to, t);
    let (Color::Indexed(_), Color::Indexed(_), Color::Rgb(r, g, b)) = (from, to, mixed) else {
        return mixed;
    };
    // SysInspect quantizes the stepped title back to the xterm palette.
    let target = (i32::from(r), i32::from(g), i32::from(b));
    let best = (16u8..=255)
        .min_by_key(|&index| {
            let (r, g, b) = indexed_to_rgb(index);
            (i32::from(r) - target.0).pow(2)
                + (i32::from(g) - target.1).pow(2)
                + (i32::from(b) - target.2).pow(2)
        })
        .unwrap_or(16);
    Color::Indexed(best)
}

fn render_title(buf: &mut Buffer, area: Rect, view: &View) {
    if area.width < 3 {
        return;
    }
    let theme = view.theme;
    let first = theme.processing[2];
    let mut segments = vec![
        (" System top ".to_owned(), first, theme.fg),
        (
            format!(" {} ", clean(&view.host, view.ascii)),
            theme.processing[3],
            theme.success[2],
        ),
    ];
    if let Some(load) = view.snapshot.load {
        segments.push((
            format!(" {:.1} avg ", load[1]),
            theme.processing[4],
            theme.fg,
        ));
    }
    let y = area.y;
    let end = area.right() - 1;
    let mut x = area.x + 1;
    x += put(
        buf,
        x,
        y,
        end - x,
        view.glyph("\u{e0b2}", "<"),
        Style::new().fg(first),
    );
    let mut previous = first;
    for (idx, (text, bg, fg)) in segments.into_iter().enumerate() {
        if idx > 0 {
            x += put(
                buf,
                x,
                y,
                end - x,
                view.glyph("\u{e0b0}", ">"),
                Style::new().fg(previous).bg(bg),
            );
        }
        x += put(buf, x, y, end - x, &text, Style::new().fg(fg).bg(bg));
        previous = bg;
    }
    x += put(
        buf,
        x,
        y,
        end - x,
        view.glyph("\u{e0b0}", ">"),
        Style::new().fg(previous),
    );
    let stops = (end - x).div_ceil(3).min(4);
    for (offset, x) in (x..end).enumerate() {
        let t = if stops > 1 {
            (offset / 3).min(usize::from(stops - 1)) as f32 / f32::from(stops - 1)
        } else {
            1.0
        };
        put(
            buf,
            x,
            y,
            1,
            view.glyph("─", "-"),
            Style::new().fg(title_gradient(previous, first, t)),
        );
    }
}

fn rule(buf: &mut Buffer, area: Rect, view: &View, label: &str, detail: &str) -> Rect {
    let (_, body) = split_top(area, 1);
    if area.is_empty() {
        return body;
    }
    let theme = view.theme;
    let end = area.right().saturating_sub(1);
    let mut x = area.x;
    x += put(
        buf,
        x,
        area.y,
        end - x,
        &format!(" {label} "),
        Style::new().fg(theme.highlight),
    );
    // Leave room for the donor's gradient rule, even at the compact console width.
    x += put(
        buf,
        x,
        area.y,
        end.saturating_sub(x).saturating_sub(4),
        detail,
        Style::new().fg(theme.fg),
    );
    let length = (end - x).max(1) as f32;
    for (index, x) in (x..end).enumerate() {
        let color = gradient(theme.primary, theme.processing[0], index as f32 / length);
        put(buf, x, area.y, 1, "/", Style::new().fg(color));
    }
    body
}

fn render_cpu(buf: &mut Buffer, area: Rect, view: &View) {
    let history = view.cpu_history.get("cpu");
    let now = history
        .and_then(|rows| rows.back())
        .map_or_else(|| "sampling…".to_owned(), |cpu| format!("{cpu:>4.1}%"));
    let up = view.snapshot.uptime.map_or_else(
        || "n/a".to_owned(),
        |secs| {
            let clock = format!("{:02}:{:02}", secs / 3600 % 24, secs / 60 % 60);
            if secs >= 86400 {
                format!("{}d {clock}", secs / 86400)
            } else {
                clock
            }
        },
    );
    let load = view.snapshot.load.map_or_else(
        || "n/a".to_owned(),
        |[a, b, c]| format!("{a:.2}/{b:.2}/{c:.2}"),
    );
    let label = clean(&format!("{now}  Uptime:{up}  Load {load} "), view.ascii);
    let body = rule(buf, area, view, "CPU", &label);
    if body.height < 2 {
        return;
    }
    let theme = view.theme;
    let cores: Vec<_> = view
        .snapshot
        .cpus
        .iter()
        .filter(|cpu| cpu.label != "cpu")
        .collect();
    let count = cores.len().max(1);
    let (columns, column_width) = core_layout(count, body.width, body.height - 1);
    let columns = columns.min((body.width.saturating_sub(18) / column_width).max(1));
    let per_column = count.div_ceil(usize::from(columns));
    let divider = body.right() - columns * column_width;
    put(
        buf,
        body.x + 1,
        body.y,
        divider - body.x - 1,
        if view.line_chart {
            " Average Load "
        } else {
            " CPU Flame "
        },
        Style::new().fg(theme.highlight),
    );
    put(
        buf,
        divider + 2,
        body.y,
        body.right() - divider - 2,
        " Per Core ",
        Style::new().fg(theme.highlight),
    );
    for y in body.y..body.bottom() {
        put(
            buf,
            divider,
            y,
            1,
            view.glyph("│", "|"),
            Style::new().fg(theme.divider),
        );
    }
    let plot = Rect::new(
        body.x + 1,
        body.y + 1,
        divider - body.x - 2,
        body.height - 1,
    );
    if let Some(history) = history {
        let average = recent(
            history,
            usize::from(plot.width) * if view.line_chart { 2 } else { 1 },
        );
        if view.line_chart {
            plot_line(buf, plot, &average, theme.average, false, view);
        } else {
            render_flame(buf, plot, &average, view);
        }
    }
    for (index, cpu) in cores.into_iter().enumerate() {
        let x = divider + (index / per_column) as u16 * column_width;
        let y = body.y + 1 + (index % per_column) as u16;
        if x.saturating_add(column_width) > body.right() || y >= body.bottom() {
            continue;
        }
        let label = cpu
            .label
            .trim_start_matches("cpu")
            .parse::<u32>()
            .unwrap_or(index as u32);
        put(
            buf,
            x,
            y,
            4,
            &format!("C{label:02}"),
            Style::new().fg(theme.success[1]),
        );
        if let Some(&pct) = view
            .cpu_history
            .get(&cpu.label)
            .and_then(|rows| rows.back())
        {
            let color = gradient(theme.success[0], theme.error[2], pct / 100.0);
            let meter_width = column_width.saturating_sub(9).clamp(4, 7);
            let filled = (pct.clamp(0.0, 100.0) * f32::from(meter_width) / 100.0).round() as u16;
            for idx in 0..meter_width {
                let (glyph, color) = if idx < filled {
                    (view.glyph("█", "#"), color)
                } else {
                    (view.glyph("░", "."), theme.divider)
                };
                put(buf, x + 4 + idx, y, 1, glyph, Style::new().fg(color));
            }
            put(
                buf,
                x + 5 + meter_width,
                y,
                4,
                &format!("{pct:>3.0}%"),
                Style::new().fg(color),
            );
        }
    }
}

fn core_layout(cores: usize, width: u16, rows: u16) -> (u16, u16) {
    let columns = u16::try_from(cores.div_ceil(usize::from(rows.max(1))))
        .unwrap_or(u16::MAX)
        .max(1);
    (columns, ((width / 2).max(16) / columns).clamp(14, 18))
}

fn recent<T: Copy>(history: &VecDeque<T>, width: usize) -> Vec<T> {
    history
        .iter()
        .skip(history.len().saturating_sub(width))
        .copied()
        .collect()
}

fn render_flame(buf: &mut Buffer, plot: Rect, average: &[f32], view: &View) {
    let width = usize::from(plot.width);
    let samples: Vec<_> = view
        .cpu_history
        .iter()
        .filter(|(label, _)| *label != "cpu")
        .map(|(_, rows)| recent(rows, width))
        .collect();
    let x_offset = width.saturating_sub(average.len());
    for (index, &mean) in average.iter().enumerate() {
        let distance = average.len() - index;
        let mut values: Vec<_> = samples
            .iter()
            .filter_map(|rows| {
                rows.get(rows.len().checked_sub(distance)?)
                    .copied()
                    .filter(|pct| *pct > 0.0)
            })
            .collect();
        if values.is_empty() && mean > 0.0 {
            values.push(mean);
        }
        values.sort_by(f32::total_cmp);
        let filled = (mean.clamp(0.0, 100.0) * f32::from(plot.height) / 100.0).round() as u16;
        let mut used = 0;
        for (&value, rows) in values.iter().zip(proportional_rows(&values, filled)) {
            let end = used + rows;
            for offset in used..end {
                let vertical = if plot.height > 1 {
                    f32::from(offset) / f32::from(plot.height - 1)
                } else {
                    1.0
                };
                let heat = ((value / 100.0) * 0.75 + (mean / 100.0) * 0.15 + vertical * 0.05)
                    .clamp(0.0, 1.0);
                let color = view.theme.flame[(heat * 5.0).round() as usize];
                put(
                    buf,
                    plot.x + (x_offset + index) as u16,
                    plot.bottom() - 1 - offset,
                    1,
                    view.glyph("█", "#"),
                    Style::new().fg(color),
                );
            }
            used = end;
        }
    }
}

fn proportional_rows(values: &[f32], height: u16) -> Vec<u16> {
    let sum = values.iter().sum::<f32>();
    let mut rows = Vec::with_capacity(values.len());
    let mut fractions = Vec::with_capacity(values.len());
    let mut assigned = 0;
    for (index, value) in values.iter().enumerate() {
        let exact = value / sum * f32::from(height);
        let whole = exact.floor() as u16;
        rows.push(whole);
        assigned += whole;
        fractions.push((index, exact - f32::from(whole)));
    }
    fractions.sort_by(|a, b| b.1.total_cmp(&a.1));
    for (index, _) in fractions
        .into_iter()
        .take(usize::from(height.saturating_sub(assigned)))
    {
        rows[index] += 1;
    }
    rows
}

fn plot_line(buf: &mut Buffer, plot: Rect, samples: &[f32], color: Color, flip: bool, view: &View) {
    if plot.is_empty() {
        return;
    }
    let mut cells = vec![0u8; usize::from(plot.width) * usize::from(plot.height)];
    let width = usize::from(plot.width) * 2;
    let height = usize::from(plot.height) * 4;
    let mut previous = None;
    let tail = &samples[samples.len().saturating_sub(width)..];
    let offset = width - tail.len();
    let mut set_dot = |x: usize, point: usize| {
        let dot = [[0, 1, 2, 6], [3, 4, 5, 7]][x % 2][point % 4];
        cells[point / 4 * usize::from(plot.width) + x / 2] |= 1 << dot;
    };
    for x in 0..width {
        let sample = x.checked_sub(offset).map_or(0.0, |index| tail[index]);
        let scaled = (sample.clamp(0.0, 100.0) * (height - 1) as f32 / 100.0).round() as usize;
        let y = if flip { scaled } else { height - 1 - scaled };
        if let Some(from) = previous {
            let steps = y.abs_diff(from).max(1);
            for step in 0..=steps {
                let t = step as f32 / steps as f32;
                let point = (from as f32 + (y as f32 - from as f32) * t).round() as usize;
                set_dot(if t < 0.5 { x - 1 } else { x }, point);
            }
        } else {
            set_dot(x, y);
        }
        previous = Some(y);
    }
    for (idx, dots) in cells.into_iter().enumerate().filter(|&(_, dots)| dots != 0) {
        let glyph = if view.ascii {
            '*'
        } else {
            char::from_u32(0x2800 + u32::from(dots)).unwrap_or(' ')
        };
        let x = plot.x + (idx % usize::from(plot.width)) as u16;
        let y = plot.y + (idx / usize::from(plot.width)) as u16;
        put(
            buf,
            x,
            y,
            1,
            glyph.encode_utf8(&mut [0; 4]),
            Style::new().fg(color),
        );
    }
}

fn render_memory(buf: &mut Buffer, area: Rect, view: &View) {
    let body = inset(rule(buf, area, view, "Mem", ""));
    if body.is_empty() {
        return;
    }
    let left = body.width / 2;
    let total = view.snapshot.memory.map(|(total, _)| total);
    let avail = view.snapshot.memory.map(|(_, avail)| avail);
    let used = total
        .zip(avail)
        .map(|(total, avail)| total.saturating_sub(avail));
    let value = |bytes: Option<u64>| bytes.map_or_else(|| "n/a".to_owned(), byte_count);
    labeled(
        buf,
        Rect {
            width: left,
            ..body
        },
        view,
        "Total",
        &value(total),
    );
    labeled(
        buf,
        Rect {
            x: body.x + left,
            width: body.width - left,
            ..body
        },
        view,
        "Used",
        &value(used),
    );
    if body.height >= 2 {
        labeled(
            buf,
            Rect {
                y: body.y + 1,
                width: left,
                ..body
            },
            view,
            "Avail",
            &value(avail),
        );
        labeled(
            buf,
            Rect {
                x: body.x + left,
                y: body.y + 1,
                width: body.width - left,
                ..body
            },
            view,
            "Swap",
            "n/a",
        );
    }
    if body.height >= 3 {
        let y = body.y + 2;
        let ram = used
            .zip(total)
            .and_then(|(used, total)| percent(used, total));
        meter_row(
            buf,
            Rect::new(body.x, y, left.saturating_sub(1), 1),
            view,
            "RAM",
            ram,
        );
        meter_row(
            buf,
            Rect::new(body.x + left, y, body.width - left, 1),
            view,
            "SWP",
            None,
        );
    }
}

fn render_disk(buf: &mut Buffer, area: Rect, view: &View) {
    let body = inset(rule(buf, area, view, "Disks", ""));
    if body.is_empty() {
        return;
    }
    let (line, pct) = view.snapshot.root_disk.map_or_else(
        || ("/  n/a".to_owned(), None),
        |(total, used)| {
            let pct = percent(used, total);
            let label = pct.map_or_else(|| " n/a".to_owned(), |value| format!("{value:>4.0}%"));
            (
                format!("/ {label} {} / {}", byte_count(used), byte_count(total)),
                pct,
            )
        },
    );
    put(
        buf,
        body.x,
        body.y,
        body.width,
        &line,
        Style::new().fg(view.theme.fg),
    );
    if body.height >= 2
        && let Some(pct) = pct
    {
        meter(buf, body.x, body.y + 1, body.width, view, pct);
    }
}

fn percent(used: u64, total: u64) -> Option<f32> {
    (total != 0).then(|| (used as f64 * 100.0 / total as f64) as f32)
}

fn labeled(buf: &mut Buffer, area: Rect, view: &View, label: &str, value: &str) {
    let x = area.x
        + put(
            buf,
            area.x,
            area.y,
            area.width,
            label,
            Style::new().fg(view.theme.success[1]),
        );
    let x = (x + 1).min(area.right());
    put(
        buf,
        x,
        area.y,
        area.right() - x,
        value,
        Style::new().fg(view.theme.fg),
    );
}

fn meter_row(buf: &mut Buffer, area: Rect, view: &View, label: &str, pct: Option<f32>) {
    let Some(pct) = pct.filter(|_| area.width >= 10) else {
        labeled(buf, area, view, label, "n/a");
        return;
    };
    let x = area.x
        + put(
            buf,
            area.x,
            area.y,
            area.width,
            label,
            Style::new().fg(view.theme.success[1]),
        );
    let value = format!("{pct:>3.0}%");
    let width = area.right() - x - 6;
    meter(buf, x + 1, area.y, width, view, pct);
    put(
        buf,
        area.right() - 5,
        area.y,
        5,
        &value,
        Style::new().fg(view.theme.fg),
    );
}

fn meter(buf: &mut Buffer, x: u16, y: u16, width: u16, view: &View, pct: f32) {
    let theme = view.theme;
    let bands = [
        theme.processing[2],
        theme.processing[4],
        theme.warning[1],
        theme.error[0],
        theme.error[2],
    ];
    let color = bands[((pct.max(0.0) / 20.0) as usize).min(4)];
    let filled = (f32::from(width) * pct.clamp(0.0, 100.0) / 100.0).round() as u16;
    for index in 0..width {
        put(
            buf,
            x + index,
            y,
            1,
            view.glyph("■", "#"),
            Style::new().fg(if index < filled { color } else { theme.divider }),
        );
    }
}

fn render_network(buf: &mut Buffer, area: Rect, view: &View) {
    let primary = view
        .net
        .iter()
        .filter(|(name, _)| name.as_str() != "lo")
        .max_by(|a, b| a.1.peak.total_cmp(&b.1.peak))
        .or_else(|| view.net.iter().next());
    let name = primary.map_or_else(String::new, |(name, _)| clean(name, view.ascii));
    let body = inset(rule(buf, area, view, "Net", &format!("{name} ")));
    if body.is_empty() {
        return;
    }
    let Some((_, history)) = primary else {
        put(
            buf,
            body.x,
            body.y,
            body.width,
            "n/a",
            Style::new().fg(view.theme.muted),
        );
        return;
    };
    let info_w = if body.height >= 5 {
        (body.width / 3).clamp(14, 18)
    } else {
        body.width
    };
    let chart = Rect {
        width: body.width - info_w,
        ..body
    };
    let latest = history.samples.back().copied();
    let theme = view.theme;
    let fmt_rate = |value| format!("{}/s", byte_value(value));
    let rates = latest.map_or_else(
        || ("n/a".to_owned(), "n/a".to_owned()),
        |(rx, tx)| (fmt_rate(rx), fmt_rate(tx)),
    );
    let lines = [
        (
            format!("{} {}", view.glyph("▼", "v"), rates.0),
            theme.success[2],
        ),
        (
            format!("{} {}", view.glyph("▲", "^"), rates.1),
            theme.primary,
        ),
        (format!("Pk {}", fmt_rate(history.peak)), theme.fg),
        (format!("Rx {}", byte_count(history.totals.0)), theme.fg),
        (format!("Tx {}", byte_count(history.totals.1)), theme.fg),
    ];
    for (row, (text, color)) in lines.into_iter().enumerate().take(usize::from(body.height)) {
        put(
            buf,
            chart.right(),
            body.y + row as u16,
            info_w,
            &text,
            Style::new().fg(color),
        );
    }
    if body.height > 5 {
        put(
            buf,
            chart.right(),
            body.y + 5,
            info_w,
            "Ifaces",
            Style::new().fg(theme.highlight),
        );
        for (row, (iface, history)) in view
            .net
            .iter()
            .enumerate()
            .take(usize::from(body.height - 6))
        {
            let marker = if *iface == name {
                view.glyph("▶", ">")
            } else {
                " "
            };
            let total = history.samples.back().map(|&(rx, tx)| fmt_rate(rx + tx));
            let text = format!(
                "{marker} {} {}",
                clean(iface, view.ascii),
                total.as_deref().unwrap_or("--")
            );
            put(
                buf,
                chart.right(),
                body.y + 6 + row as u16,
                info_w,
                &text,
                Style::new().fg(theme.muted),
            );
        }
    }
    if chart.width < 5 || chart.height < 4 {
        return;
    }
    put(
        buf,
        chart.x,
        chart.y,
        2,
        "Dn",
        Style::new().fg(theme.success[2]),
    );
    put(
        buf,
        chart.x,
        chart.bottom() - 1,
        2,
        "Up",
        Style::new().fg(theme.primary),
    );
    let (rx, tx) = split_top(
        Rect {
            x: chart.x + 3,
            width: chart.width - 4,
            ..chart
        },
        chart.height / 2,
    );
    let sample_width = usize::from(rx.width) * if view.line_chart { 2 } else { 1 };
    let latest = recent(&history.samples, sample_width);
    let scale = latest
        .iter()
        .fold(1.0f64, |peak, &(r, t)| peak.max(r).max(t));
    for (plot, flipped, from, to) in [
        (rx, false, theme.success[0], theme.success[1]),
        (tx, true, theme.processing[1], theme.processing[4]),
    ] {
        let samples: Vec<_> = latest
            .iter()
            .map(|&(rx, tx)| (if flipped { tx } else { rx } / scale * 100.0) as f32)
            .collect();
        if view.line_chart {
            plot_line(buf, plot, &samples, to, flipped, view);
        } else {
            let start = plot.right().saturating_sub(samples.len() as u16);
            for (offset, value) in samples.into_iter().enumerate() {
                let height = (value * f32::from(plot.height) / 100.0).round() as u16;
                let height = height.max(u16::from(value > 0.0));
                for idx in 0..height {
                    let y = if flipped {
                        plot.y + idx
                    } else {
                        plot.bottom() - 1 - idx
                    };
                    let t = if plot.height > 1 {
                        f32::from(idx) / f32::from(plot.height - 1)
                    } else {
                        1.0
                    };
                    let color = gradient(to, from, t);
                    put(
                        buf,
                        start + offset as u16,
                        y,
                        1,
                        view.glyph("█", "#"),
                        Style::new().fg(color),
                    );
                }
            }
        }
    }
}

fn render_tasks(buf: &mut Buffer, area: Rect, view: &View) {
    let rows = view.rows();
    if view.show_trace
        && let Some(trace) = &view.trace
    {
        let body = inset(rule(
            buf,
            area,
            view,
            "Recorded DTrace",
            &format!("{:?} ", trace.health),
        ));
        let head = "    PID  CALL  COUNT  ERROR     AVG us     MAX us".to_owned();
        let lines = trace.rows.iter().map(|row| {
            format!(
                "{:>7}  {:#04x}  {:>5}  {:>5}  {:>9.2}  {:>9.2}",
                row.pid,
                row.syscall,
                row.completed,
                row.errors,
                row.total_ns as f64 / row.completed as f64 / 1000.0,
                row.max_ns as f64 / 1000.0,
            )
        });
        text_rows(buf, body, view, std::iter::once(head).chain(lines));
    } else if view.detail
        && let Some(process) = rows.iter().find(|row| Some(row.key()) == view.selected)
    {
        let body = inset(rule(buf, area, view, "Process details", ""));
        let mut lines = vec![
            clean(&process.command, view.ascii),
            format!(
                "PID {}  PPID {}  {}  threads {}",
                process.pid, process.parent, process.state, process.threads
            ),
            format!(
                "RSS {}  VSZ {}",
                byte_count(process.resident_pages.saturating_mul(4096)),
                byte_count(process.virtual_bytes)
            ),
            format!(
                "Faults: {} minor / {} major",
                process.minor_faults, process.major_faults
            ),
        ];
        if let Some(io) = &process.io {
            lines.push(format!(
                "Logical I/O: read {} / written {}",
                byte_count(io.logical.0),
                byte_count(io.logical.1)
            ));
            if let Some((rx, tx)) = io.network {
                lines.push(format!(
                    "Socket payload: received {} / sent {}",
                    byte_count(rx),
                    byte_count(tx)
                ));
            }
        }
        text_rows(buf, body, view, lines.into_iter());
    } else {
        render_processes(buf, area, view, &rows);
    }
}

fn text_rows(buf: &mut Buffer, area: Rect, view: &View, lines: impl Iterator<Item = String>) {
    for (offset, text) in lines.take(usize::from(area.height)).enumerate() {
        put(
            buf,
            area.x,
            area.y + offset as u16,
            area.width,
            &text,
            Style::new().fg(view.theme.fg),
        );
    }
}

fn render_processes(buf: &mut Buffer, area: Rect, view: &View, rows: &[&Process]) {
    let theme = view.theme;
    let (stats, subtitle) = match view.sort {
        Sort::Network => (
            Some((&view.process_net, ["RX/s", "TX/s"])),
            "TCP/UDP payload ",
        ),
        Sort::Io => (
            Some((&view.process_io, ["Read/s", "Write/s"])),
            "Logical I/O ",
        ),
        _ => (None, ""),
    };
    let body = inset(rule(buf, area, view, "Proc", subtitle));
    if body.width < 22 || body.height < 2 {
        return;
    }
    let pid_width = if body.width >= 38 { 7 } else { 5 };
    let left_width = if body.width >= 36 { 10 } else { 7 };
    let right_width = if stats.is_some() { left_width } else { 6 };
    let name_width = body
        .width
        .saturating_sub(pid_width + left_width + right_width + 3);
    let name_x = body.x + pid_width + 1;
    let left_x = name_x + name_width + 1;
    let right_x = left_x + left_width + 1;
    let labels = stats.map_or(["Mem", "CPU%"], |(_, labels)| labels);
    let headers = [
        (body.x, pid_width, "PID", Sort::Pid),
        (name_x, name_width, "Program", Sort::Name),
        (left_x, left_width, labels[0], Sort::Memory),
        (right_x, right_width, labels[1], Sort::Cpu),
    ];
    for (x, width, label, sort) in headers {
        let active = view.sort == sort || (x == left_x && stats.is_some());
        let title = if active {
            let arrow = if view.ascending {
                view.glyph("▲", "^")
            } else {
                view.glyph("▼", "v")
            };
            format!("{label}{arrow}")
        } else {
            label.to_owned()
        };
        let style = if active {
            Style::new()
                .fg(theme.success[2])
                .add_modifier(Modifier::BOLD)
        } else {
            Style::new().fg(theme.success[1])
        };
        table_cell(buf, x, body.y, width, &title, x != name_x, style);
    }
    let height = usize::from(body.height - 1);
    let selected = rows.iter().position(|row| Some(row.key()) == view.selected);
    let mut start = view.scroll.get().min(rows.len().saturating_sub(height));
    if let Some(selected) = selected {
        start = start
            .min(selected)
            .max((selected + 1).saturating_sub(height));
    }
    view.scroll.set(start);
    for (offset, process) in rows.iter().skip(start).take(height).enumerate() {
        let y = body.y + 1 + offset as u16;
        let selected = selected == Some(start + offset);
        let style = if selected {
            Style::new().bg(theme.selected).fg(theme.fg)
        } else {
            Style::new().fg(theme.muted)
        };
        if selected {
            buf.set_style(Rect::new(body.x, y, body.width, 1), style);
        }
        let key = process.key();
        let cpu = view.process_cpu.get(&key).copied();
        let (left, right) = if let Some((rates, _)) = stats {
            rates.get(&key).map_or_else(
                || ("--".to_owned(), "--".to_owned()),
                |&(read, write)| (byte_value(read), byte_value(write)),
            )
        } else {
            (
                byte_count(process.resident_pages.saturating_mul(4096)),
                cpu.map_or_else(|| "--".to_owned(), |pct| format!("{pct:.1}")),
            )
        };
        let heat = [
            theme.processing[0],
            theme.processing[1],
            theme.processing[2],
            theme.processing[3],
            theme.warning[0],
            theme.warning[1],
            theme.warning[2],
            theme.error[0],
            theme.error[1],
            theme.error[2],
        ];
        let command = clean(&process.command, view.ascii);
        let command = ellipsis(&command, usize::from(name_width), view.ascii);
        let command_color = cpu.map_or(theme.fg, |cpu| match cpu {
            p if p > 100.0 => theme.average,
            p => heat[((p.max(0.0) / 10.0) as usize).min(9)],
        });
        table_cell(
            buf,
            body.x,
            y,
            pid_width,
            &process.pid.to_string(),
            true,
            style,
        );
        table_cell(
            buf,
            name_x,
            y,
            name_width,
            &command,
            false,
            style.fg(command_color),
        );
        table_cell(buf, left_x, y, left_width, &left, true, style);
        table_cell(buf, right_x, y, right_width, &right, true, style);
    }
    let mut scroll = ScrollbarState::default()
        .content_length(rows.len().max(1))
        .position(start);
    Scrollbar::default()
        .begin_symbol(None)
        .end_symbol(None)
        .track_symbol(Some(view.glyph("⣿", ":")))
        .thumb_symbol(view.glyph("█", "#"))
        .track_style(Style::new().fg(theme.selected))
        .thumb_style(Style::new().fg(theme.muted))
        .render(
            Rect::new(body.right(), body.y + 1, 1, body.height - 1),
            buf,
            &mut scroll,
        );
}

fn table_cell(buf: &mut Buffer, x: u16, y: u16, width: u16, text: &str, right: bool, style: Style) {
    let pad = if right {
        usize::from(width).saturating_sub(text.width()) as u16
    } else {
        0
    };
    put(buf, x + pad, y, width - pad, text, style);
}

fn ellipsis(text: &str, width: usize, ascii: bool) -> String {
    if text.width() <= width {
        return text.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    let mut remaining = width - 1;
    let mut out: String = text
        .chars()
        .take_while(|ch| {
            let size = ch.width().unwrap_or(0);
            if size > remaining {
                return false;
            }
            remaining -= size;
            true
        })
        .collect();
    out.push(if ascii { '~' } else { '…' });
    out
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

fn byte_count(count: u64) -> String {
    byte_value(count as f64)
}

fn byte_value(mut value: f64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    for (index, unit) in UNITS.iter().enumerate() {
        if value < 1024.0 || index == UNITS.len() - 1 {
            return format!("{value:.1} {unit}");
        }
        value /= 1024.0;
    }
    unreachable!()
}
