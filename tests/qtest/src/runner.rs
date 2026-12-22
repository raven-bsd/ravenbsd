// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Process execution with serial capture, scripted dialogue, ANSI stripping and a hard timeout.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::case::{Case, ExpectExit};
use crate::dialogue::Dialogue;
use crate::matcher;

/// How long QEMU may take to exit after the last expectation before the harness reaps it.
///
/// A guest that prints its final marker and then fails to leave the test-exit path must not keep
/// the case alive until its (possibly 1800 s) timeout. The grace lets a healthy QEMU flush the
/// final serial lines and exit on its own; after that the harness terminates the process group.
pub(crate) const COMPLETION_GRACE: Duration = Duration::from_secs(2);

/// A process to execute and the time it may run.
pub(crate) struct RunSpec {
    pub program: String,
    pub args: Vec<String>,
    pub timeout: Duration,
    pub keep_ansi: bool,
}

/// Why a `[[step]]` did not finish.
#[derive(Debug)]
pub(crate) struct StepFailure {
    /// Zero-based step index in file order.
    pub index: usize,
    /// The wait regex, or the send text, of the pending step.
    pub pattern: String,
    /// What happened instead.
    pub reason: String,
    /// The last serial lines (at most 20).
    pub lines: Vec<String>,
}

/// Captured output and exit status.
pub(crate) struct RunOutput {
    pub lines: Vec<String>,
    pub status: Option<i32>,
    pub timed_out: bool,
    /// The run was stopped after every expectation matched; `status` is `None` when QEMU had to
    /// be reaped (it stayed alive past [`COMPLETION_GRACE`]).
    pub completed: bool,
    /// Set when the scripted dialogue did not finish.
    pub step_failure: Option<StepFailure>,
    /// Set when a `[[forbid]]` line matched and the run was stopped before the exit.
    pub forbidden_failure: bool,
}

/// A `send` payload beginning with `@qmp:<socket>:<key,...>` is a QMP key chord, not serial text.
///
/// The case supplies the QMP socket through `qemu_extra`:
/// `-qmp unix:build/qtest/<case>.qmp,server=on,wait=off`. This keeps QEMU's serial stdio
/// untouched and gives the harness a side channel for `send-key`.
/// Extract the QMP socket path from the QEMU argument vector.
fn qmp_path(args: &[String]) -> Option<PathBuf> {
    for pair in args.windows(2) {
        if pair[0] != "-qmp" {
            continue;
        }
        let path = pair[1].strip_prefix("unix:")?;
        let path = path.split(',').next()?;
        if !path.is_empty() {
            return Some(PathBuf::from(path));
        }
    }
    None
}

fn qmp_action(payload: &[u8]) -> Option<(PathBuf, Vec<String>)> {
    let text = core::str::from_utf8(payload).ok()?;
    let rest = text.strip_prefix("@qmp:")?;
    let (path, keys) = rest.split_once(':')?;
    if path.is_empty() || keys.is_empty() {
        return None;
    }
    let keys: Vec<String> = keys
        .split(',')
        .filter(|key| !key.is_empty())
        .map(str::to_string)
        .collect();
    if keys.is_empty() {
        return None;
    }
    Some((PathBuf::from(path), keys))
}

/// Restrict scripted QMP to keyboard events and emulated carrier changes.
fn qmp_command(keys: &[String]) -> Result<Value> {
    if keys.first().is_some_and(|s| s == "set-link") {
        let [_, name, level] = keys else {
            bail!("set-link needs a device and level")
        };
        if name.is_empty() || !matches!(level.as_str(), "up" | "down") {
            bail!("invalid device or carrier level")
        }
        return Ok(json!({"execute":"set_link","arguments":{"name":name,"up":level=="up"}}));
    }
    let keys: Vec<Value> = keys
        .iter()
        .map(|key| json!({"type":"qcode","data":key}))
        .collect();
    Ok(json!({"execute":"send-key","arguments":{"keys":keys,"hold-time":500}}))
}

/// A small QMP client for scripted guest actions.
struct QmpClient {
    stream: std::os::unix::net::UnixStream,
    reader: BufReader<std::os::unix::net::UnixStream>,
}

impl QmpClient {
    fn connect(path: &PathBuf) -> Result<Self> {
        let mut last = None;
        for _ in 0..300 {
            match std::os::unix::net::UnixStream::connect(path) {
                Ok(stream) => {
                    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
                    let mut client = Self {
                        reader: BufReader::new(stream.try_clone()?),
                        stream,
                    };
                    client.handshake()?;
                    return Ok(client);
                }
                Err(error) => {
                    last = Some(error);
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }
        Err(anyhow::anyhow!(
            "QMP socket did not appear: {}",
            last.map(|error| error.to_string())
                .unwrap_or_else(|| "unknown error".to_string())
        ))
    }

    fn handshake(&mut self) -> Result<()> {
        let mut greeting = String::new();
        self.reader.read_line(&mut greeting)?;
        if greeting.trim().is_empty() {
            bail!("QMP greeting is empty");
        }
        self.command(json!({"execute": "qmp_capabilities"}))
    }

    fn action(&mut self, keys: &[String]) -> Result<()> {
        self.command(qmp_command(keys)?)
    }

    fn command(&mut self, command: Value) -> Result<()> {
        let mut line = serde_json::to_vec(&command)?;
        line.push(b'\n');
        self.stream.write_all(&line)?;
        self.stream.flush()?;
        loop {
            let mut response = String::new();
            let read = self.reader.read_line(&mut response)?;
            if read == 0 {
                bail!("QMP connection closed");
            }
            let response: Value = serde_json::from_str(response.trim())?;
            if let Some(error) = response.get("error") {
                bail!("QMP error: {error}");
            }
            if response.get("return").is_some() {
                return Ok(());
            }
        }
    }
}

/// Run `spec`, streaming stdout line by line and killing the process group on timeout.
#[cfg(test)]
pub(crate) fn run(spec: &RunSpec) -> Result<RunOutput> {
    run_inner(spec, None, None, None)
}

/// Run `spec` with a scripted dialogue on the guest's serial input.
///
/// The child's stdin is a pipe: every `send` is written there, which is the QEMU serial input
/// under `-serial stdio` / `-nographic`. A step that cannot finish (its timeout, the case
/// timeout, or the process exiting first) is reported in [`RunOutput::step_failure`].
#[cfg(test)]
pub(crate) fn run_dialogue(spec: &RunSpec, dialogue: &mut Dialogue) -> Result<RunOutput> {
    run_inner(spec, Some(dialogue), None, None)
}

/// Run a case under the harness lifecycle.
///
/// Once every expectation has matched (and the dialogue, if any, is complete) the guest has
/// produced its complete log. QEMU gets [`COMPLETION_GRACE`] to exit on its own; if it does not,
/// the process group is terminated and reaped so the serial pipe and image/vars handles are
/// closed. A background guest that never reaches its last expectation is unaffected.
pub(crate) fn run_watched(
    spec: &RunSpec,
    dialogue: Option<&mut Dialogue>,
    case: &Case,
    serial_log: Option<&Path>,
) -> Result<RunOutput> {
    run_inner(spec, dialogue, Some(case), serial_log)
}

fn run_inner(
    spec: &RunSpec,
    mut dialogue: Option<&mut Dialogue>,
    watch: Option<&Case>,
    serial_log: Option<&Path>,
) -> Result<RunOutput> {
    // The on-disk log is the evidence when an external cap kills the runner before it can write
    // the final report. It is overwritten with the cleaned lines by `write_outcome` on success.
    let serial_log = match serial_log {
        Some(path) => {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)
                    .with_context(|| format!("creating log directory {}", parent.display()))?;
            }
            Some(
                fs::File::create(path)
                    .with_context(|| format!("creating serial log {}", path.display()))?,
            )
        }
        None => None,
    };
    let mut command = Command::new(&spec.program);
    command
        .args(&spec.args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if dialogue.is_some() {
        command.stdin(Stdio::piped());
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("starting `{}`", spec.program))?;
    let stdout = child
        .stdout
        .take()
        .context("child process has no captured stdout")?;
    let mut stdin = child.stdin.take();
    let mut qmp = match qmp_path(&spec.args) {
        Some(path) => Some(
            QmpClient::connect(&path)
                .with_context(|| format!("connecting to QMP socket {}", path.display()))?,
        ),
        None => None,
    };
    let (sender, receiver) = mpsc::channel();
    let reader = thread::spawn(move || {
        let mut stdout = stdout;
        let mut serial_log = serial_log;
        let mut buffer = [0u8; 65_536];
        loop {
            match stdout.read(&mut buffer) {
                Ok(0) => break,
                Ok(length) => {
                    if let Some(log) = serial_log.as_mut() {
                        let _ = log.write_all(&buffer[..length]);
                        let _ = log.flush();
                    }
                    if sender.send(buffer[..length].to_vec()).is_err() {
                        break;
                    }
                }
                Err(error) => {
                    let _ = sender.send(format!("<serial read error: {error}>\n").into_bytes());
                    break;
                }
            }
        }
    });

    let started = Instant::now();
    let mut lines = Vec::new();
    let mut raw = Vec::new();
    let mut timed_out = false;
    let mut completed = false;
    let mut complete_since: Option<Instant> = None;
    let mut next_complete_check = started;
    let mut step_failure: Option<StepFailure> = None;
    let mut forbidden_failure = false;
    loop {
        if child.try_wait()?.is_some() {
            break;
        }
        let now = Instant::now();
        if now.duration_since(started) >= spec.timeout {
            timed_out = true;
            kill_tree(&mut child);
            break;
        }
        if let Some(case) = watch {
            // Checking the whole log is cheap at this cadence and keeps the ordered expectation
            // semantics identical to the final verdict.
            if now >= next_complete_check {
                next_complete_check = now + Duration::from_millis(25);
                let matches = matcher::evaluate(case, &lines);
                if !matches.forbidden_hits.is_empty() {
                    forbidden_failure = true;
                    kill_tree(&mut child);
                    drop(stdin.take());
                    break;
                }
                if expectations_complete(case, &lines, dialogue.as_deref()) {
                    complete_since.get_or_insert(now);
                } else {
                    complete_since = None;
                }
            }
            if complete_since.is_some_and(|since| now.duration_since(since) >= COMPLETION_GRACE) {
                completed = true;
                kill_tree(&mut child);
                drop(stdin.take());
                break;
            }
        }
        if let Some(active) = dialogue.as_deref_mut() {
            if let Some(deadline) = active.wait_deadline()
                && now >= deadline
                && let Some((index, pattern, timeout)) = active.pending_step()
            {
                step_failure = Some(StepFailure {
                    index,
                    pattern: pattern.to_string(),
                    reason: format!("no matching serial line within {} s", timeout.as_secs()),
                    lines: tail(&lines, 20),
                });
                kill_tree(&mut child);
                break;
            }
            let pending = active
                .pending_step()
                .map(|(index, pattern, _)| (index, pattern.to_string()));
            if let Some(payload) = active.poll_send(now) {
                let mut action_error = None;
                if let Some((path, keys)) = qmp_action(&payload) {
                    if qmp.is_none() {
                        match QmpClient::connect(&path) {
                            Ok(client) => qmp = Some(client),
                            Err(error) => action_error = Some(format!("QMP connect: {error:#}")),
                        }
                    }
                    if action_error.is_none()
                        && let Some(client) = qmp.as_mut()
                        && let Err(error) = client.action(&keys)
                    {
                        action_error = Some(format!("QMP action: {error:#}"));
                    }
                } else {
                    write_stdin(&mut stdin, &payload);
                }
                if let Some(reason) = action_error {
                    let (index, pattern) = pending.unwrap_or_else(|| (0, "qmp".to_string()));
                    step_failure = Some(StepFailure {
                        index,
                        pattern,
                        reason,
                        lines: tail(&lines, 20),
                    });
                    kill_tree(&mut child);
                    break;
                }
            }
        }
        let remaining = spec.timeout.saturating_sub(started.elapsed());
        let slice = remaining.min(Duration::from_millis(10));
        match receiver.recv_timeout(slice) {
            Ok(chunk) => consume(&chunk, &mut raw, &mut lines, &mut dialogue, spec.keep_ansi),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                // stdout closed but the process is still alive; poll until it exits.
                thread::sleep(Duration::from_millis(1));
            }
        }
    }
    // Close the serial input and QMP side channel before reaping so no handle survives the run.
    drop(stdin.take());
    drop(qmp.take());
    let status = child.wait()?.code();
    if let Some(path) = qmp_path(&spec.args) {
        let _ = std::fs::remove_file(path);
    }
    let _ = reader.join();
    for chunk in receiver.try_iter() {
        consume(&chunk, &mut raw, &mut lines, &mut dialogue, spec.keep_ansi);
    }
    if !raw.is_empty() {
        let line = clean_bytes(&raw, spec.keep_ansi);
        raw.clear();
        if let Some(active) = dialogue.as_deref_mut() {
            active.line(&line, Instant::now());
        }
        lines.push(line);
    }
    if let Some(active) = dialogue
        && step_failure.is_none()
        && !active.is_complete()
        && let Some((index, pattern, _)) = active.pending_step()
    {
        let reason = if timed_out {
            format!(
                "the case timed out after {} s before this step finished",
                spec.timeout.as_secs()
            )
        } else {
            "the process exited before this step finished".to_string()
        };
        step_failure = Some(StepFailure {
            index,
            pattern: pattern.to_string(),
            reason,
            lines: tail(&lines, 20),
        });
    }

    Ok(RunOutput {
        lines,
        status,
        timed_out,
        completed,
        step_failure,
        forbidden_failure,
    })
}

/// Whether the guest has produced everything the case asks for.
///
/// The final verdict still re-evaluates the same rules; this is only the early-stop predicate.
/// Cases that expect a timeout never complete this way, and a case with no `[[expect]]` keeps
/// the original process-driven lifetime.
fn expectations_complete(case: &Case, lines: &[String], dialogue: Option<&Dialogue>) -> bool {
    if case.spec.expect_exit == ExpectExit::Timeout || case.expects.is_empty() {
        return false;
    }
    if dialogue.is_some_and(|active| !active.is_complete()) {
        return false;
    }
    let matches = matcher::evaluate(case, lines);
    matches.unmatched.is_empty() && matches.forbidden_hits.is_empty()
}

/// Split a raw serial chunk into complete lines and feed the dialogue.
fn consume(
    chunk: &[u8],
    raw: &mut Vec<u8>,
    lines: &mut Vec<String>,
    dialogue: &mut Option<&mut Dialogue>,
    keep_ansi: bool,
) {
    for &byte in chunk {
        if byte == b'\n' {
            let line = clean_bytes(raw, keep_ansi);
            raw.clear();
            if let Some(active) = dialogue.as_deref_mut() {
                active.line(&line, Instant::now());
            }
            lines.push(line);
        } else {
            raw.push(byte);
        }
    }
    if let Some(active) = dialogue.as_deref_mut() {
        let partial = clean_bytes(raw, keep_ansi);
        active.partial(&partial, Instant::now());
    }
}

fn write_stdin(stdin: &mut Option<ChildStdin>, payload: &[u8]) {
    if let Some(pipe) = stdin.as_mut() {
        // A guest that exited already closes the pipe; the exit classification reports that.
        let _ = pipe.write_all(payload);
        let _ = pipe.flush();
    }
}

fn tail(lines: &[String], count: usize) -> Vec<String> {
    let start = lines.len().saturating_sub(count);
    lines[start..].to_vec()
}

fn clean_bytes(bytes: &[u8], keep_ansi: bool) -> String {
    let line = String::from_utf8_lossy(bytes).into_owned();
    // Colour assertions inspect the renderer's escapes verbatim (K192); that transcript is
    // unchanged.
    if keep_ansi {
        return line.replace('\r', "");
    }
    // The VT line editor returns the cursor to column zero with CR on every redraw and erases
    // below the cursor; the terminal then overwrites the row. Deleting every CR (K192)
    // concatenated the redraw frames and the output into one row, so apply the row semantics.
    apply_terminal_row(&line)
}

/// Render one physical serial line the way the terminal did.
///
/// The interactive renderer redraws with `\r` (carriage return), `\x1b[J` (erase below the
/// cursor) and `\x1b[<n>C` (cursor forward); see `brush-interactive/src/vt/render.rs`
/// `VtRenderer::draw`. Reproducing those operations keeps the logical row the guest drew and
/// lets an output line that rewinds with `\r` replace the prompt echo instead of merging with
/// it. Escape sequences that are not part of the VT row model stay in the text, exactly as the
/// previous stripper left them.
fn apply_terminal_row(line: &str) -> String {
    let characters: Vec<char> = line.chars().collect();
    let mut row: Vec<char> = Vec::new();
    let mut column = 0usize;
    let mut index = 0usize;
    while index < characters.len() {
        match characters[index] {
            '\r' => column = 0,
            '\u{8}' => column = column.saturating_sub(1),
            '\t' => {
                let next = (column / 8 + 1) * 8;
                while column < next {
                    put_cell(&mut row, column, ' ');
                    column += 1;
                }
            }
            '\u{1b}' => {
                if let Some((end, parameters, command)) = csi(&characters, index) {
                    apply_csi(parameters, command, &mut row, &mut column);
                    index = end;
                    continue;
                }
                put_cell(&mut row, column, '\u{1b}');
                column += 1;
            }
            character => {
                put_cell(&mut row, column, character);
                column += 1;
            }
        }
        index += 1;
    }
    row.into_iter().collect()
}

/// One CSI sequence starting at `start`: the end index, its parameters and its final byte.
///
/// The accepted grammar is the one the K192 stripper matched: `\x1b[` parameters `[0-9;?]*`,
/// intermediate bytes `[ -/]*`, then a final byte `[@-~]`.
fn csi(characters: &[char], start: usize) -> Option<(usize, &[char], char)> {
    if characters.get(start + 1) != Some(&'[') {
        return None;
    }
    let mut index = start + 2;
    let parameters_start = index;
    while matches!(characters.get(index), Some('0'..='9' | ';' | '?')) {
        index += 1;
    }
    let parameters_end = index;
    while matches!(characters.get(index), Some(' '..='/')) {
        index += 1;
    }
    let command = *characters.get(index)?;
    if !('@'..='~').contains(&command) {
        return None;
    }
    Some((
        index + 1,
        &characters[parameters_start..parameters_end],
        command,
    ))
}

/// Apply one row-local CSI command; row and screen motion are ignored in this line model.
fn apply_csi(parameters: &[char], command: char, row: &mut Vec<char>, column: &mut usize) {
    match command {
        'J' => match csi_parameter(parameters, 0, 0) {
            0 => row.truncate((*column).min(row.len())),
            1 => blank_cells(row, *column),
            _ => row.clear(),
        },
        'K' => match csi_parameter(parameters, 0, 0) {
            0 => row.truncate((*column).min(row.len())),
            1 => blank_cells(row, *column),
            _ => row.clear(),
        },
        'C' => *column = column.saturating_add(csi_parameter(parameters, 0, 1)),
        'D' => *column = column.saturating_sub(csi_parameter(parameters, 0, 1)),
        'G' => *column = csi_parameter(parameters, 0, 1).saturating_sub(1),
        'H' | 'f' => *column = csi_parameter(parameters, 1, 1).saturating_sub(1),
        _ => {}
    }
}

/// The `index`-th decimal parameter, or `default` when it is absent or empty.
fn csi_parameter(parameters: &[char], index: usize, default: usize) -> usize {
    let mut field = 0usize;
    let mut value = 0usize;
    let mut present = false;
    for &character in parameters {
        if character == ';' {
            if field == index {
                return if present { value } else { default };
            }
            field += 1;
            value = 0;
            present = false;
        } else if field == index && character.is_ascii_digit() {
            value = value
                .saturating_mul(10)
                .saturating_add((character as u8 - b'0') as usize);
            present = true;
        }
    }
    if field == index && present {
        value
    } else {
        default
    }
}

/// Write one cell, padding with blanks when the cursor is past the current row.
fn put_cell(row: &mut Vec<char>, column: usize, character: char) {
    if column < row.len() {
        row[column] = character;
    } else {
        row.resize(column, ' ');
        row.push(character);
    }
}

/// Blank the cells before the cursor (`\x1b[1J` / `\x1b[1K`).
fn blank_cells(row: &mut [char], column: usize) {
    let end = column.min(row.len());
    row[..end].fill(' ');
}

#[cfg(unix)]
fn kill_tree(child: &mut Child) {
    let pid = child.id();
    let _ = Command::new("kill")
        .args(["-s", "KILL", "--", &format!("-{pid}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
}

#[cfg(not(unix))]
fn kill_tree(child: &mut Child) {
    let _ = child.kill();
}

#[cfg(test)]
#[path = "runner_ut.rs"]
mod tests;
