// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Solaris-style selection and formatting for named RavenBSD statistics.

use core::fmt;

use crate::{KstatUnit, Value};

/// One statistic within a named record.
pub struct Metric<'a> {
    /// Provider name.
    pub module: &'a str,
    /// Provider instance, such as a logical CPU number.
    pub instance: &'a str,
    /// Named group within the provider.
    pub name: &'a str,
    /// Counter or gauge within the group.
    pub statistic: &'a str,
    /// Category usable as a query filter.
    pub class: &'a str,
    /// Measurement unit.
    pub unit: KstatUnit,
    /// Sampled value.
    pub value: Value,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Human,
    Parseable,
    List,
    Ndjson,
}

/// Options for a one-shot or sampled query.
pub struct Query<'a> {
    filters: [Option<&'a str>; 5],
    selector: [Option<&'a str>; 4],
    format: Format,
    /// Seconds between samples.
    pub interval: Option<u64>,
    /// Maximum number of samples when sampling periodically.
    pub count: Option<u64>,
    /// Whether usage text was requested.
    pub help: bool,
}

impl Query<'_> {
    /// Skip observation sources excluded by the module filters.
    #[must_use]
    pub fn wants_module(&self, module: &str) -> bool {
        [self.selector[0], self.filters[0]]
            .into_iter()
            .all(|pattern| pattern.is_none_or(|pattern| glob(pattern, module)))
    }

    /// Check all supplied selectors and filters.
    #[must_use]
    pub fn matches(&self, metric: &Metric<'_>) -> bool {
        let fields = [
            metric.module,
            metric.instance,
            metric.name,
            metric.statistic,
        ];
        self.selector
            .iter()
            .zip(fields)
            .chain(
                self.filters
                    .iter()
                    .zip(fields.into_iter().chain([metric.class])),
            )
            .all(|(pattern, value)| pattern.is_none_or(|pattern| glob(pattern, value)))
    }

    /// Write one selected numeric statistic.
    pub fn write(&self, metric: &Metric<'_>, out: &mut impl fmt::Write) -> fmt::Result {
        let Metric {
            module,
            instance,
            name,
            statistic,
            class,
            unit,
            value,
        } = metric;
        match self.format {
            Format::List => writeln!(out, "{module}:{instance}:{name}:{statistic}"),
            Format::Parseable => writeln!(out, "{module}:{instance}:{name}:{statistic}\t{value}"),
            Format::Human => writeln!(
                out,
                "{module}:{instance}:{name}:{statistic}\t{value} {} ({class})",
                unit.as_str()
            ),
            Format::Ndjson => {
                write!(
                    out,
                    "{{\"name\":\"{module}:{instance}:{name}:{statistic}\",\"class\":\"{class}\",\"type\":\"{}\",\"unit\":\"{}\",\"value\":",
                    value.kind().as_str(),
                    unit.as_str()
                )?;
                match value {
                    Value::Text(text) => crate::write_json_string(out, text.as_str())?,
                    value => write!(out, "{value}")?,
                }
                writeln!(out, "}}")
            }
        }
    }
}

/// Parse `[selector] [interval [count]]`, field filters and output modes.
pub fn parse<'a>(args: impl IntoIterator<Item = &'a str>) -> Result<Query<'a>, &'static str> {
    let mut query = Query {
        filters: [None; 5],
        selector: [None; 4],
        format: Format::Human,
        interval: None,
        count: None,
        help: false,
    };
    let mut args = args.into_iter();
    let mut operands = false;
    let mut has_selector = false;
    while let Some(arg) = args.next() {
        if !operands && arg == "--" {
            operands = true;
            continue;
        }
        if !operands && arg.starts_with('-') {
            let field = match arg {
                "-m" => 0,
                "-i" => 1,
                "-n" => 2,
                "-s" => 3,
                "-c" => 4,
                _ => {
                    if matches!(arg, "-h" | "--help") {
                        query.help = true;
                        continue;
                    }
                    if query.format != Format::Human {
                        return Err("select only one output mode");
                    }
                    query.format = match arg {
                        "-p" => Format::Parseable,
                        "-l" => Format::List,
                        "--ndjson" => Format::Ndjson,
                        _ => return Err("unknown option"),
                    };
                    continue;
                }
            };
            let pattern = args.next().ok_or("missing filter pattern")?;
            if pattern.is_empty() || pattern.starts_with('-') || query.filters[field].is_some() {
                return Err("invalid or duplicate filter");
            }
            query.filters[field] = Some(pattern);
            continue;
        }
        operands = true;
        if arg.bytes().all(|byte| byte.is_ascii_digit()) {
            let number: u64 = arg
                .parse()
                .map_err(|_| "invalid sample interval or count")?;
            if number == 0 {
                return Err("interval and count must be positive");
            }
            if query.interval.is_none() && number <= u64::MAX / 1_000_000_000 {
                query.interval = Some(number);
            } else if query.interval.is_some() && query.count.is_none() {
                query.count = Some(number);
            } else {
                return Err("invalid sample interval or count");
            }
        } else {
            if has_selector || query.interval.is_some() {
                return Err("unexpected operand");
            }
            for (index, field) in arg.split(':').enumerate() {
                *query
                    .selector
                    .get_mut(index)
                    .ok_or("too many selector fields")? = (!field.is_empty()).then_some(field);
            }
            has_selector = true;
        }
    }
    Ok(query)
}

fn glob(pattern: &str, value: &str) -> bool {
    let (pattern, value) = (pattern.as_bytes(), value.as_bytes());
    let (mut p, mut v) = (0, 0);
    let mut star = None;
    while v < value.len() {
        match pattern.get(p) {
            Some(b'*') => {
                p += 1;
                star = Some((p, v));
            }
            Some(byte) if *byte == b'?' || *byte == value[v] => {
                p += 1;
                v += 1;
            }
            _ => match star {
                Some((after_star, from)) => {
                    p = after_star;
                    v = from + 1;
                    star = Some((p, v));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|byte| *byte == b'*')
}
