// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! S884: strict reconciliation of the vendored RavenBSD `libc` module against the
//! shipped C headers.
//!
//! The C side is measured by clang: a generated probe includes the public header
//! tree for the target architecture and records every declaration as an integer in
//! a constant array, which is read back from LLVM IR. The Rust side is measured by
//! rustc: a generated `libc` consumer compiles the same declarations for the target
//! and records them the same way. Any size, alignment, field offset or constant
//! value that differs is a finding. Names that the headers declare but the probe
//! cannot measure are findings too, so the check cannot silently shrink its subset.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{TOOLCHAIN_LIBC, strip_comments};

/// The vendored module path relative to the repository root.
pub const MODULE_PATH: &str = "toolchain/vendor/libc/src/unix/ravenbsd/mod.rs";

/// The two architectures whose C and Rust ABI is measured.
pub const ARCHES: &[&str] = &["x86_64", "aarch64"];

/// One `pub const NAME: TYPE = ...` declaration of the vendored module.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConstDecl {
    /// The declared name.
    pub name: String,
    /// The declared Rust type before `=`.
    pub ty: String,
}

/// One field of a vendored `struct` or `union`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FieldDecl {
    /// The field name.
    pub name: String,
    /// The declared Rust type.
    pub ty: String,
    /// Whether the field is `pub` (only those are usable through `libc`).
    pub public: bool,
}

/// One `struct` or `union` of the vendored module.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StructDecl {
    /// The type name.
    pub name: String,
    /// `struct` or `union`.
    pub kind: &'static str,
    /// The direct fields in declaration order.
    pub fields: Vec<FieldDecl>,
}

/// A measured value/offset with the label it came from.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Measurement {
    /// Constant name to value.
    pub constants: BTreeMap<String, i64>,
    /// Record name to its measured layout.
    pub records: BTreeMap<String, RecordMeasurement>,
}

/// Measured C layout of one record.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RecordMeasurement {
    /// The C spelling that resolved, `typedef` or `tag`.
    pub form: String,
    /// `sizeof`.
    pub size: i64,
    /// `_Alignof`.
    pub align: i64,
    /// Rust field name to C field offset.
    pub offsets: BTreeMap<String, i64>,
    /// The C field names reported by the compiler for the record.
    pub c_fields: BTreeSet<String>,
}

/// Parse the constants and records of the vendored module.
#[must_use]
pub fn parse_module(text: &str) -> (Vec<ConstDecl>, Vec<StructDecl>) {
    let clean = strip_comments(text);
    let mut constants = Vec::new();
    let mut cursor = 0usize;
    while let Some(offset) = clean[cursor..].find("pub const ") {
        let start = cursor + offset + "pub const ".len();
        if clean[start..].starts_with("fn ") {
            cursor = start;
            continue;
        }
        let Some(end) = clean[start..].find(';') else {
            break;
        };
        let declaration = &clean[start..start + end];
        cursor = start + end + 1;
        let Some((name, after)) = declaration.split_once(':') else {
            continue;
        };
        let Some((ty, _expression)) = after.split_once('=') else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        constants.push(ConstDecl {
            name: name.to_string(),
            ty: ty.trim().to_string(),
        });
    }

    let mut records = Vec::new();
    for (marker, kind) in [("pub struct ", "struct"), ("pub union ", "union")] {
        let mut cursor = 0usize;
        while let Some(offset) = clean[cursor..].find(marker) {
            let start = cursor + offset + marker.len();
            let Some(brace) = clean[start..].find('{') else {
                break;
            };
            let name = clean[start..start + brace].trim();
            if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                cursor = start;
                continue;
            }
            let body_start = start + brace + 1;
            let mut depth = 1usize;
            let mut index = body_start;
            while index < clean.len() && depth > 0 {
                match clean.as_bytes()[index] {
                    b'{' => depth += 1,
                    b'}' => depth -= 1,
                    _ => {}
                }
                index += 1;
            }
            let body_end = index.saturating_sub(1);
            let body = &clean[body_start..body_end];
            cursor = index;
            records.push(StructDecl {
                name: name.to_string(),
                kind,
                fields: parse_fields(body),
            });
        }
    }
    records.sort_by(|a, b| a.name.cmp(&b.name));
    (constants, records)
}

fn parse_fields(body: &str) -> Vec<FieldDecl> {
    let mut fields = Vec::new();
    for line in body.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("#[") {
            continue;
        }
        let (public, rest) = match line.strip_prefix("pub ") {
            Some(rest) => (true, rest),
            None => (false, line),
        };
        let Some((name, after)) = rest.split_once(':') else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let ty = after.trim().trim_end_matches(',').trim();
        if ty.is_empty() {
            continue;
        }
        // The 32-bit-only padding is not part of the two 64-bit targets measured here.
        fields.push(FieldDecl {
            name: name.to_string(),
            ty: ty.to_string(),
            public,
        });
    }
    fields
}

/// Whether a Rust declaration holds an integer value that can be cast to `i64`.
#[must_use]
pub fn is_integer_type(ty: &str) -> bool {
    let ty = ty.trim();
    if ty.contains('*') || ty.contains('<') || ty.contains('[') || ty.contains('(') {
        return false;
    }
    let base = ty.trim_start_matches("crate::");
    matches!(
        base,
        "i8" | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "c_char"
            | "c_schar"
            | "c_uchar"
            | "c_short"
            | "c_ushort"
            | "c_int"
            | "c_uint"
            | "c_long"
            | "c_ulong"
            | "c_longlong"
            | "c_ulonglong"
            | "size_t"
            | "ssize_t"
            | "mode_t"
            | "uid_t"
            | "gid_t"
            | "nlink_t"
            | "tcflag_t"
            | "speed_t"
            | "cc_t"
            | "clockid_t"
            | "idtype_t"
            | "rlim_t"
            | "dev_t"
            | "ino_t"
            | "blkcnt_t"
            | "blksize_t"
            | "off_t"
            | "time_t"
            | "suseconds_t"
            | "pid_t"
            | "uintptr_t"
            | "intptr_t"
            | "sa_family_t"
            | "in_port_t"
            | "in_addr_t"
            | "fsblkcnt_t"
            | "fsfilcnt_t"
    )
}

/// The repository root, resolved from this crate's manifest directory.
#[must_use]
pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")))
}

/// The public headers a C translation unit sees, in a stable include order.
const INCLUDES: &[&str] = &[
    "sys/epoll.h",
    "sys/event.h",
    "sys/socket.h",
    "sys/stat.h",
    "sys/statvfs.h",
    "sys/statfs.h",
    "sys/resource.h",
    "sys/select.h",
    "sys/ioctl.h",
    "sys/mman.h",
    "sys/uio.h",
    "sys/utsname.h",
    "sys/wait.h",
    "sys/time.h",
    "sys/un.h",
    "sys/sysinfo.h",
    "sys/file.h",
    "net/if.h",
    "net/route.h",
    "netinet/in.h",
    "netinet/tcp.h",
    "netdb.h",
    "signal.h",
    "pthread.h",
    "dirent.h",
    "pwd.h",
    "grp.h",
    "semaphore.h",
    "dlfcn.h",
    "ifaddrs.h",
    "termios.h",
    "time.h",
    "unistd.h",
    "langinfo.h",
    "fcntl.h",
    "locale.h",
    "stdlib.h",
    "stdio.h",
    "poll.h",
    "errno.h",
    "string.h",
    "strings.h",
    "sys/sysctl.h",
    "sys/signalfd.h",
    "sys/eventfd.h",
    "sys/inotify.h",
    "sys/xattr.h",
    "sys/syscall.h",
    "sys/mount.h",
    "linux/magic.h",
    "linux/fs.h",
    "linux/filter.h",
    "spawn.h",
    "utmp.h",
];

fn header_roots(repo: &Path, arch: &str) -> Vec<PathBuf> {
    vec![
        repo.join("libc/ravenlibc/include"),
        repo.join(format!("libc/ravenlibc/arch/{arch}/include")),
        repo.join("libc/ravenlibc/abi/generated/include"),
        repo.join(format!("libc/ravenlibc/abi/generated/include/arch/{arch}")),
    ]
}

fn clang_args(repo: &Path, arch: &str) -> Vec<String> {
    let mut args = vec![
        "clang".to_string(),
        format!("--target={arch}-unknown-ravenbsd"),
        "-nostdinc".to_string(),
        "-D__ravenbsd__=1".to_string(),
        "-D__unix__=1".to_string(),
        "-ferror-limit=0".to_string(),
    ];
    for root in header_roots(repo, arch) {
        args.push("-isystem".to_string());
        args.push(root.display().to_string());
    }
    let resource = Command::new("clang")
        .arg("-print-resource-dir")
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|text| text.trim().to_string())
        .unwrap_or_default();
    if !resource.is_empty() {
        args.push("-isystem".to_string());
        args.push(format!("{resource}/include"));
    }
    args
}

fn include_block() -> String {
    let mut text = String::new();
    for header in INCLUDES {
        let _ = writeln!(text, "#include <{header}>");
    }
    text
}

/// The C-side measurement of one architecture.
pub fn c_measure(
    repo: &Path,
    arch: &str,
    constants: &[ConstDecl],
    records: &[StructDecl],
) -> Result<Measurement, String> {
    if !ARCHES.contains(&arch) {
        return Err(format!("unsupported architecture {arch}"));
    }
    let work = repo.join("target/s884-abi");
    std::fs::create_dir_all(&work).map_err(|error| format!("{}: {error}", work.display()))?;
    let mut lines: Vec<(String, String)> = Vec::new();

    for constant in constants
        .iter()
        .filter(|constant| is_integer_type(&constant.ty))
    {
        lines.push((
            format!("C:{}", constant.name),
            format!("(long long)({})", constant.name),
        ));
    }
    for record in records {
        for form in ["struct", ""] {
            let ty = if form.is_empty() {
                record.name.clone()
            } else {
                format!("struct {}", record.name)
            };
            let suffix = if form.is_empty() { "typedef" } else { "tag" };
            lines.push((
                format!("S:{}-{suffix}", record.name),
                format!("(long long)sizeof({ty})"),
            ));
            lines.push((
                format!("A:{}-{suffix}", record.name),
                format!("(long long)_Alignof({ty})"),
            ));
            for field in &record.fields {
                if !field.public {
                    continue;
                }
                let Some(c_field) = c_field_name(&record.name, &field.name) else {
                    continue;
                };
                lines.push((
                    format!("F:{}-{}-{suffix}", record.name, field.name),
                    format!("(long long)offsetof({ty}, {c_field})"),
                ));
            }
        }
    }

    let values = compile_values(repo, arch, &work, "c-values", lines)?;
    let mut measurement = Measurement::default();
    let mut size_forms: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
    let mut field_forms: BTreeMap<(String, String), BTreeMap<String, i64>> = BTreeMap::new();
    for (label, value) in values {
        let mut parts = label.splitn(2, ':');
        let kind = parts.next().unwrap_or("");
        let rest = parts.next().unwrap_or("");
        match kind {
            "C" => {
                measurement.constants.insert(rest.to_string(), value);
            }
            "S" | "A" => {
                let (name, suffix) = split_suffix(rest);
                size_forms
                    .entry(format!("{kind}:{name}"))
                    .or_default()
                    .insert(suffix, value);
            }
            "F" => {
                let mut rest_parts = rest.rsplitn(2, '-');
                let suffix = rest_parts.next().unwrap_or("").to_string();
                let name_field = rest_parts.next().unwrap_or("");
                let Some((name, field)) = name_field.split_once('-') else {
                    continue;
                };
                field_forms
                    .entry((name.to_string(), field.to_string()))
                    .or_default()
                    .insert(suffix, value);
            }
            _ => {}
        }
    }
    for record in records {
        let Some(forms) = size_forms.get(&format!("S:{}", record.name)) else {
            continue;
        };
        let (form, size) = if let Some(size) = forms.get("tag") {
            ("tag", *size)
        } else if let Some(size) = forms.get("typedef") {
            ("typedef", *size)
        } else {
            continue;
        };
        let align = size_forms
            .get(&format!("A:{}", record.name))
            .and_then(prefer)
            .unwrap_or(0);
        let mut measured = RecordMeasurement {
            form: form.to_string(),
            size,
            align,
            ..RecordMeasurement::default()
        };
        for field in &record.fields {
            if let Some(forms) = field_forms.get(&(record.name.clone(), field.name.clone()))
                && let Some(value) = prefer(forms)
            {
                measured.offsets.insert(field.name.clone(), value);
            }
        }
        measurement.records.insert(record.name.clone(), measured);
    }

    measurement.records = attach_c_fields(repo, arch, &work, records, measurement.records)?;
    Ok(measurement)
}

fn split_suffix(rest: &str) -> (String, String) {
    match rest.rsplit_once('-') {
        Some((name, suffix)) => (name.to_string(), suffix.to_string()),
        None => (rest.to_string(), String::new()),
    }
}

fn prefer(forms: &BTreeMap<String, i64>) -> Option<i64> {
    // A struct tag is the real record. A same-named function hides a typedef in the
    // ordinary identifier namespace, and `sizeof(function)` is a GNU extension that
    // yields 1, so the typedef form is only a fallback for genuine typedef-only names.
    forms.get("tag").or_else(|| forms.get("typedef")).copied()
}

/// Map a Rust field name to the C member that carries the same bytes.
fn c_field_name(record: &str, field: &str) -> Option<String> {
    match (record, field) {
        ("epoll_event", "u64") => Some("data".to_string()),
        ("stat", "st_atime") => Some("st_atim.tv_sec".to_string()),
        ("stat", "st_atime_nsec") => Some("st_atim.tv_nsec".to_string()),
        ("stat", "st_mtime") => Some("st_mtim.tv_sec".to_string()),
        ("stat", "st_mtime_nsec") => Some("st_mtim.tv_nsec".to_string()),
        ("stat", "st_ctime") => Some("st_ctim.tv_sec".to_string()),
        ("stat", "st_ctime_nsec") => Some("st_ctim.tv_nsec".to_string()),
        ("stat", "st_birthtime") => Some("st_birthtim.tv_sec".to_string()),
        ("stat", "st_birthtime_nsec") => Some("st_birthtim.tv_nsec".to_string()),
        ("stat", "st_bsdflags") => Some("st_bsdflags".to_string()),
        ("ifaddrs", "ifa_dstaddr") => Some("ifa_ifu".to_string()),
        (_, name) if name.starts_with('_') || name.starts_with("pad") => None,
        (_, name) => Some(name.to_string()),
    }
}

fn record_type(record: &StructDecl, form: &str) -> String {
    if form == "tag" {
        format!("struct {}", record.name)
    } else {
        record.name.clone()
    }
}

fn attach_c_fields(
    repo: &Path,
    arch: &str,
    work: &Path,
    records: &[StructDecl],
    mut measured: BTreeMap<String, RecordMeasurement>,
) -> Result<BTreeMap<String, RecordMeasurement>, String> {
    let mut forms: BTreeMap<String, String> = records
        .iter()
        .filter(|record| measured.contains_key(&record.name))
        .map(|record| {
            let form = measured
                .get(&record.name)
                .map_or("tag".to_string(), |record| record.form.clone());
            (record.name.clone(), form)
        })
        .collect();
    for _round in 0..8 {
        let mut instantiations = String::new();
        let mut order = Vec::new();
        for (name, form) in &forms {
            let record = records.iter().find(|record| &record.name == name);
            let Some(record) = record else {
                continue;
            };
            let ty = record_type(record, form);
            let _ = writeln!(instantiations, "{ty} s884_{name};");
            order.push(name.clone());
        }
        let source = work.join(format!("c-fields-{arch}.c"));
        std::fs::write(&source, format!("{}\n{instantiations}", include_block()))
            .map_err(|error| format!("{}: {error}", source.display()))?;
        let mut args = clang_args(repo, arch);
        args.extend([
            "-Xclang".to_string(),
            "-fdump-record-layouts-complete".to_string(),
            "-fsyntax-only".to_string(),
            source.display().to_string(),
        ]);
        let output = Command::new(&args[0])
            .args(&args[1..])
            .output()
            .map_err(|error| format!("clang: {error}"))?;
        if output.status.success() {
            let dump = String::from_utf8_lossy(&output.stdout);
            let fields = parse_layout_fields(&dump);
            for name in order {
                if let Some(record) = measured.get_mut(&name)
                    && let Some(names) = fields.get(&name)
                {
                    record.c_fields = names.clone();
                }
            }
            return Ok(measured);
        }
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let first_body_line = include_block().lines().count() + 1;
        let mut changed = false;
        for line in stderr.lines() {
            let Some((location, _)) = line.split_once(": error: ") else {
                continue;
            };
            let mut parts = location.rsplitn(3, ':');
            let Some(column) = parts.next() else {
                continue;
            };
            if column.parse::<usize>().is_err() {
                continue;
            }
            let Some(number) = parts.next() else {
                continue;
            };
            let Ok(number) = number.parse::<usize>() else {
                continue;
            };
            let Some(line_index) = (number - 1).checked_sub(first_body_line) else {
                continue;
            };
            let Some(name) = order.get(line_index) else {
                continue;
            };
            if let Some(form) = forms.get_mut(name) {
                *form = if form == "tag" {
                    "typedef".to_string()
                } else {
                    "tag".to_string()
                };
                changed = true;
            }
        }
        if !changed {
            return Err(format!("clang field dump failed: {stderr}"));
        }
    }
    Err(format!("{arch}: field form resolution did not settle"))
}

fn parse_layout_fields(dump: &str) -> BTreeMap<String, BTreeSet<String>> {
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut current: Option<String> = None;
    for line in dump.lines() {
        let Some((_, rest)) = line.split_once('|') else {
            continue;
        };
        let rest = rest.trim_end();
        if let Some(rest) = rest.strip_prefix(" struct ") {
            let name = rest.trim();
            if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                current = Some(name.to_string());
                out.entry(name.to_string()).or_default();
            }
            continue;
        }
        if let Some(rest) = rest.strip_prefix(" union ") {
            let name = rest.trim();
            if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                current = Some(name.to_string());
                out.entry(name.to_string()).or_default();
            }
            continue;
        }
        if rest.trim_start().starts_with("[sizeof=") {
            current = None;
            continue;
        }
        if let Some(name) = current.as_ref() {
            // Direct fields are indented by exactly three spaces after the `|`
            // marker; nested record members are deeper and are not fields of this
            // record. The field name is the last identifier of the line.
            let spaces = rest.len() - rest.trim_start().len();
            if spaces == 3 {
                let field = rest.trim_end();
                if field.is_empty() {
                    continue;
                }
                if let Some(name_part) = field.split_whitespace().last()
                    && name_part
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    out.entry(name.clone())
                        .or_default()
                        .insert(name_part.to_string());
                }
            }
        }
    }
    out
}

/// Compile a generated C values array and return label/value pairs, dropping
/// lines the compiler rejects (a missing macro, member or type).
fn compile_values(
    repo: &Path,
    arch: &str,
    work: &Path,
    name: &str,
    mut lines: Vec<(String, String)>,
) -> Result<Vec<(String, i64)>, String> {
    let source = work.join(format!("{name}-{arch}.c"));
    let object = work.join(format!("{name}-{arch}.ll"));
    for _round in 0..64 {
        let mut body = String::new();
        for (_, expression) in &lines {
            let _ = writeln!(body, "    {expression},");
        }
        let text = format!(
            "{}\nconst long long S884_C_VALUES[] = {{\n{body}}};\n",
            include_block()
        );
        std::fs::write(&source, &text).map_err(|error| format!("{}: {error}", source.display()))?;
        let mut args = clang_args(repo, arch);
        args.extend([
            "-S".to_string(),
            "-emit-llvm".to_string(),
            "-O1".to_string(),
            "-o".to_string(),
            object.display().to_string(),
            source.display().to_string(),
        ]);
        let output = Command::new(&args[0])
            .args(&args[1..])
            .output()
            .map_err(|error| format!("clang: {error}"))?;
        if output.status.success() {
            let ir = std::fs::read_to_string(&object)
                .map_err(|error| format!("{}: {error}", object.display()))?;
            let values = parse_c_values(&ir)?;
            if values.len() != lines.len() {
                return Err(format!(
                    "{}: measured {} values for {} declarations",
                    arch,
                    values.len(),
                    lines.len()
                ));
            }
            let labels: Vec<String> = lines.into_iter().map(|(label, _)| label).collect();
            return Ok(labels.into_iter().zip(values).collect());
        }
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let mut drop = BTreeSet::new();
        let first_body_line = include_block().lines().count() + 2;
        for line in stderr.lines() {
            // clang diagnostics are `file:LINE:COL: error: message`.
            let Some((location, _)) = line.split_once(": error: ") else {
                continue;
            };
            let mut parts = location.rsplitn(3, ':');
            let Some(column) = parts.next() else {
                continue;
            };
            if column.parse::<usize>().is_err() {
                continue;
            }
            let Some(number) = parts.next() else {
                continue;
            };
            if let Ok(number) = number.parse::<usize>()
                && let Some(line_index) = (number - 1).checked_sub(first_body_line)
                && let Some((label, _)) = lines.get(line_index)
            {
                drop.insert(label.clone());
            }
        }
        if drop.is_empty() {
            return Err(format!("clang failed for {arch}:\n{stderr}"));
        }
        lines.retain(|(label, _)| !drop.contains(label));
    }
    Err(format!("{arch}: too many C probe rounds"))
}

fn parse_c_values(ir: &str) -> Result<Vec<i64>, String> {
    let Some(start) = ir.find("@S884_C_VALUES") else {
        return Err("the C probe has no S884_C_VALUES symbol".to_string());
    };
    let tail = &ir[start..];
    let Some(open) = tail.find("x i64] [") else {
        return Err(format!(
            "unexpected C probe shape: {}",
            &tail[..tail.len().min(200)]
        ));
    };
    let values = &tail[open + "x i64] [".len()..];
    let Some(end) = values.find(']') else {
        return Err("unterminated C probe array".to_string());
    };
    let mut out = Vec::new();
    for item in values[..end].split(',') {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let Some((_, number)) = item.split_once(' ') else {
            return Err(format!("unexpected C value `{item}`"));
        };
        out.push(
            number
                .parse::<i64>()
                .map_err(|error| format!("C value `{item}`: {error}"))?,
        );
    }
    Ok(out)
}

/// Measure the Rust side for one architecture.
pub fn rust_measure(
    repo: &Path,
    arch: &str,
    constants: &[ConstDecl],
    records: &[StructDecl],
    c: &Measurement,
) -> Result<Measurement, String> {
    let crate_dir = repo.join(format!("target/s884-abi/rust-{arch}"));
    std::fs::create_dir_all(crate_dir.join("src"))
        .map_err(|error| format!("{}: {error}", crate_dir.display()))?;
    let libc = repo.join("toolchain/vendor/libc");
    let manifest = format!(
        "[package]\nname = \"s884-rust-probe\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\
         [lib]\npath = \"src/lib.rs\"\n[dependencies]\nlibc = {{ path = \"{}\" }}\n[workspace]\n",
        libc.display()
    );
    std::fs::write(crate_dir.join("Cargo.toml"), manifest)
        .map_err(|error| format!("{crate_dir:?}: {error}"))?;

    let mut expressions: Vec<String> = Vec::new();
    let mut labels: Vec<String> = Vec::new();
    for constant in constants {
        if !is_integer_type(&constant.ty) || !c.constants.contains_key(&constant.name) {
            continue;
        }
        labels.push(constant.name.clone());
        expressions.push(format!("libc::{} as i64", constant.name));
    }
    for record in records {
        let Some(measured) = c.records.get(&record.name) else {
            continue;
        };
        labels.push(format!("{}#size", record.name));
        expressions.push(format!(
            "core::mem::size_of::<libc::{}>() as i64",
            record.name
        ));
        labels.push(format!("{}#align", record.name));
        expressions.push(format!(
            "core::mem::align_of::<libc::{}>() as i64",
            record.name
        ));
        for field in &record.fields {
            if !field.public || !measured.offsets.contains_key(&field.name) {
                continue;
            }
            labels.push(format!("{}#{}", record.name, field.name));
            expressions.push(format!(
                "core::mem::offset_of!(libc::{}, {}) as i64",
                record.name, field.name
            ));
        }
    }
    let mut source = String::from("#![no_std]\nextern crate libc;\n#[no_mangle]\n");
    let _ = writeln!(
        source,
        "pub static S884_ABI_VALUES: [i64; {}] = [",
        expressions.len()
    );
    for expression in &expressions {
        let _ = writeln!(source, "    {expression},");
    }
    source.push_str("];\n");
    std::fs::write(crate_dir.join("src/lib.rs"), source)
        .map_err(|error| format!("{crate_dir:?}: {error}"))?;

    let target_dir = repo.join(format!("target/s884-abi/build-{arch}"));
    let output = Command::new("cargo")
        .current_dir(repo)
        .env("RUSTUP_TOOLCHAIN", "ravenbsd")
        .env("RUSTFLAGS", "--emit=llvm-ir")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .arg("build")
        .arg("--offline")
        .arg("--target")
        .arg(format!("{arch}-unknown-ravenbsd"))
        .arg("--target-dir")
        .arg(&target_dir)
        .arg("--manifest-path")
        .arg(crate_dir.join("Cargo.toml"))
        .output()
        .map_err(|error| format!("cargo: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "rust probe for {arch} failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let deps = target_dir.join(format!("{arch}-unknown-ravenbsd/debug/deps"));
    let mut ir_path = None;
    if let Ok(entries) = std::fs::read_dir(&deps) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "ll")
                && let Ok(text) = std::fs::read_to_string(&path)
                && text.contains("@S884_ABI_VALUES")
            {
                ir_path = Some(path);
                break;
            }
        }
    }
    let Some(ir_path) = ir_path else {
        return Err(format!("no Rust probe IR under {}", deps.display()));
    };
    let ir = std::fs::read_to_string(&ir_path)
        .map_err(|error| format!("{}: {error}", ir_path.display()))?;
    let values = parse_rust_values(&ir)?;
    if values.len() != labels.len() {
        return Err(format!(
            "rust probe for {arch}: {} values for {} labels",
            values.len(),
            labels.len()
        ));
    }
    let mut measurement = Measurement::default();
    for (label, value) in labels.iter().zip(values) {
        if let Some(name) = label.strip_suffix("#size") {
            measurement
                .records
                .entry(name.to_string())
                .or_default()
                .size = value;
        } else if let Some(name) = label.strip_suffix("#align") {
            measurement
                .records
                .entry(name.to_string())
                .or_default()
                .align = value;
        } else if let Some((name, field)) = label.rsplit_once('#') {
            measurement
                .records
                .entry(name.to_string())
                .or_default()
                .offsets
                .insert(field.to_string(), value);
        } else {
            measurement.constants.insert(label.clone(), value);
        }
    }
    Ok(measurement)
}

fn parse_rust_values(ir: &str) -> Result<Vec<i64>, String> {
    let Some(start) = ir.find("@S884_ABI_VALUES") else {
        return Err("the Rust probe has no S884_ABI_VALUES symbol".to_string());
    };
    let tail = &ir[start..];
    let Some(open) = tail.find("c\"") else {
        return Err(format!(
            "unexpected Rust probe shape: {}",
            &tail[..tail.len().min(200)]
        ));
    };
    let bytes = &tail[open + 2..];
    let mut raw = Vec::new();
    let mut chars = bytes.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => break,
            '\\' => {
                if chars.peek() == Some(&'\\') {
                    let _ = chars.next();
                    raw.push(0x5c);
                } else if chars.peek() == Some(&'"') {
                    let _ = chars.next();
                    raw.push(0x22);
                } else {
                    let high = chars.next().unwrap_or('0');
                    let low = chars.next().unwrap_or('0');
                    let value = u8::from_str_radix(&format!("{high}{low}"), 16)
                        .map_err(|error| format!("bad IR escape {high}{low}: {error}"))?;
                    raw.push(value);
                }
            }
            other => raw.extend_from_slice(other.to_string().as_bytes()),
        }
    }
    let mut out = Vec::new();
    for chunk in raw.chunks_exact(8) {
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(chunk);
        out.push(i64::from_le_bytes(bytes));
    }
    Ok(out)
}

/// The bit width of an integer declaration.
#[must_use]
pub fn const_width(ty: &str) -> u32 {
    let base = ty.trim().trim_start_matches("crate::");
    match base {
        "i8" | "u8" | "c_char" | "c_schar" | "c_uchar" => 8,
        "i16" | "u16" | "c_short" | "c_ushort" => 16,
        "i32" | "u32" | "c_int" | "c_uint" | "mode_t" | "uid_t" | "gid_t" | "nlink_t"
        | "tcflag_t" | "speed_t" | "cc_t" | "clockid_t" | "idtype_t" | "sa_family_t"
        | "in_port_t" | "in_addr_t" => 32,
        _ => 64,
    }
}

fn normalized(value: i64, width: u32) -> u64 {
    match width {
        8 => u64::from(value as u8),
        16 => u64::from(value as u16),
        32 => u64::from(value as u32),
        _ => value as u64,
    }
}

/// Compare the C authority with the Rust measurement.
#[must_use]
pub fn compare(c: &Measurement, rust: &Measurement, constants: &[ConstDecl]) -> Vec<String> {
    let mut findings = Vec::new();
    let widths: BTreeMap<&str, u32> = constants
        .iter()
        .map(|constant| (constant.name.as_str(), const_width(&constant.ty)))
        .collect();
    for (name, expected) in &c.constants {
        let width = widths.get(name.as_str()).copied().unwrap_or(64);
        match rust.constants.get(name) {
            Some(actual) if normalized(*actual, width) == normalized(*expected, width) => {}
            Some(actual) => findings.push(format!("{name}: Rust {actual}, C {expected}")),
            None => findings.push(format!("{name}: missing from the Rust probe")),
        }
    }
    for (name, expected) in &c.records {
        let Some(actual) = rust.records.get(name) else {
            findings.push(format!("{name}: missing from the Rust probe"));
            continue;
        };
        if actual.size != expected.size {
            findings.push(format!(
                "{name}: Rust size {}, C {}",
                actual.size, expected.size
            ));
        }
        if actual.align != expected.align {
            findings.push(format!(
                "{name}: Rust align {}, C {}",
                actual.align, expected.align
            ));
        }
        for (field, offset) in &expected.offsets {
            match actual.offsets.get(field) {
                Some(rust_offset) if rust_offset == offset => {}
                Some(rust_offset) => findings.push(format!(
                    "{name}.{field}: Rust offset {rust_offset}, C {offset}"
                )),
                None => findings.push(format!("{name}.{field}: missing from the Rust probe")),
            }
        }
    }
    findings
}

/// Report every C field of a measured record that no public Rust field covers.
#[must_use]
pub fn uncovered_c_fields(records: &[StructDecl], c: &Measurement) -> Vec<String> {
    let mut findings = Vec::new();
    for record in records {
        let Some(measured) = c.records.get(&record.name) else {
            continue;
        };
        let mut covered: BTreeSet<String> = BTreeSet::new();
        for field in record.fields.iter().filter(|field| field.public) {
            if let Some(c_name) = c_field_name(&record.name, &field.name) {
                covered.insert(c_name.clone());
                if let Some((base, _)) = c_name.split_once('.') {
                    covered.insert(base.to_string());
                }
            }
        }
        for name in record_fields_for_stat(&record.name, &measured.c_fields) {
            covered.insert(name);
        }
        for field in &measured.c_fields {
            if is_private_field(field) || covered.contains(field) {
                continue;
            }
            findings.push(format!(
                "{}: C field {field} has no Rust field",
                record.name
            ));
        }
    }
    findings
}

fn record_fields_for_stat(record: &str, fields: &BTreeSet<String>) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if record != "stat" {
        return out;
    }
    for name in fields {
        if let Some(base) = name.strip_suffix("im") {
            out.insert(format!("{base}im"));
        }
    }
    out
}

fn is_private_field(name: &str) -> bool {
    name.starts_with('_')
        || name.contains("pad")
        || name.contains("spare")
        || name.contains("reserved")
        || name.starts_with('(')
        || name.is_empty()
}

/// Whether any shipped header mentions `name` as an identifier.
#[must_use]
pub fn header_mentions(repo: &Path, arch: &str, name: &str) -> bool {
    for root in header_roots(repo, arch) {
        if !root.is_dir() {
            continue;
        }
        if header_tree_mentions(&root, name) {
            return true;
        }
    }
    false
}

fn header_tree_mentions(root: &Path, name: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if header_tree_mentions(&path, name) {
                return true;
            }
        } else if path.extension().is_some_and(|ext| ext == "h")
            && let Ok(text) = std::fs::read_to_string(&path)
            && identifier_present(&text, name)
        {
            return true;
        }
    }
    false
}

fn identifier_present(text: &str, name: &str) -> bool {
    let bytes = text.as_bytes();
    let needle = name.as_bytes();
    let mut start = 0usize;
    while let Some(offset) = text[start..].find(name) {
        let position = start + offset;
        let before_ok = position == 0 || !is_ident_byte(bytes[position - 1]);
        let after = position + needle.len();
        let after_ok = after >= bytes.len() || !is_ident_byte(bytes[after]);
        if before_ok && after_ok {
            return true;
        }
        start = position + 1;
    }
    false
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// The vendored module text used by the check and the generator.
#[must_use]
pub fn module_text() -> &'static str {
    TOOLCHAIN_LIBC
}

/// The Rust source a target probe needs to assert the C-measured values.
#[must_use]
pub fn render_target_check(
    arch: &str,
    constants: &[ConstDecl],
    records: &[StructDecl],
    c: &Measurement,
) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "// Generated for {arch} from the shipped C headers; do not edit."
    );
    out.push_str("pub fn check() {\n");
    for constant in constants {
        if !is_integer_type(&constant.ty) {
            continue;
        }
        let Some(value) = c.constants.get(&constant.name) else {
            continue;
        };
        let width = const_width(&constant.ty);
        let cast = match width {
            8 => "u8",
            16 => "u16",
            32 => "u32",
            _ => "u64",
        };
        let _ = writeln!(
            out,
            "    assert_eq!(libc::{} as i64 as {cast}, {value}i64 as {cast}, \"{}\");",
            constant.name, constant.name
        );
    }
    for record in records {
        let Some(measured) = c.records.get(&record.name) else {
            continue;
        };
        let _ = writeln!(
            out,
            "    assert!(core::mem::size_of::<libc::{}>() == {}usize, \"{} size\");",
            record.name, measured.size, record.name
        );
        let _ = writeln!(
            out,
            "    assert!(core::mem::align_of::<libc::{}>() == {}usize, \"{} align\");",
            record.name, measured.align, record.name
        );
        for (field, offset) in &measured.offsets {
            let _ = writeln!(
                out,
                "    assert!(core::mem::offset_of!(libc::{}, {}) == {}usize, \"{}.{} offset\");",
                record.name, field, offset, record.name, field
            );
        }
    }
    out.push_str("}\n");
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#[path = "s884_ut.rs"]
mod tests;
