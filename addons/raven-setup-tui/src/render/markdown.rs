// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Small dependency-free Markdown renderer for document overlays.
//!
//! It implements the subset used by module descriptions and query results: headings, paragraphs,
//! bullet and numbered lists, block quotes, fenced code blocks, horizontal rules, and inline
//! bold/italic/code spans.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::theme::DashboardTheme;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct InlineFlags {
    bold: bool,
    italic: bool,
    code: bool,
}

#[derive(Clone, Debug)]
struct StyledWord {
    text: String,
    flags: InlineFlags,
    space_before: bool,
}

fn style_for(flags: InlineFlags, color: Color, theme: DashboardTheme) -> Style {
    let mut style = Style::new().fg(if flags.code { theme.average } else { color });
    if flags.code || flags.bold {
        style = style.add_modifier(Modifier::BOLD);
    }
    if flags.italic {
        style = style.add_modifier(Modifier::ITALIC);
    }
    style
}

fn parse_inline_segments(text: &str, base: InlineFlags) -> Vec<(String, InlineFlags)> {
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut flags = base;
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '`' {
            if !current.is_empty() {
                segments.push((std::mem::take(&mut current), flags));
            }
            flags.code = !flags.code;
            continue;
        }
        if character == '*' && !flags.code {
            if chars.peek() == Some(&'*') {
                if !current.is_empty() {
                    segments.push((std::mem::take(&mut current), flags));
                }
                chars.next();
                flags.bold = !flags.bold;
                continue;
            }
            let can_open = chars.peek().is_some_and(|next| !next.is_whitespace());
            if can_open || flags.italic {
                if !current.is_empty() {
                    segments.push((std::mem::take(&mut current), flags));
                }
                flags.italic = !flags.italic;
                continue;
            }
        }
        if character == '_' && !flags.code {
            if chars.peek() == Some(&'_') {
                if !current.is_empty() {
                    segments.push((std::mem::take(&mut current), flags));
                }
                chars.next();
                flags.bold = !flags.bold;
                continue;
            }
            let can_open = chars.peek().is_some_and(|next| !next.is_whitespace());
            if can_open || flags.italic {
                if !current.is_empty() {
                    segments.push((std::mem::take(&mut current), flags));
                }
                flags.italic = !flags.italic;
                continue;
            }
        }
        current.push(character);
    }
    if !current.is_empty() {
        segments.push((current, flags));
    }
    segments
}

fn tokenize(segments: Vec<(String, InlineFlags)>) -> Vec<StyledWord> {
    let mut words = Vec::new();
    let mut pending_space = false;
    for (text, flags) in segments {
        let mut current = String::new();
        for character in text.chars() {
            if character.is_whitespace() {
                if !current.is_empty() {
                    words.push(StyledWord {
                        text: std::mem::take(&mut current),
                        flags,
                        space_before: pending_space,
                    });
                }
                pending_space = !words.is_empty();
            } else {
                current.push(character);
            }
        }
        if !current.is_empty() {
            words.push(StyledWord {
                text: current,
                flags,
                space_before: pending_space,
            });
            pending_space = false;
        }
    }
    words
}

fn display_width(spans: &[Span<'static>]) -> usize {
    spans
        .iter()
        .map(|span| UnicodeWidthStr::width(span.content.as_ref()))
        .sum()
}

fn wrap_words(
    words: &[StyledWord],
    width: usize,
    theme: DashboardTheme,
    color: Color,
    prefix: Vec<Span<'static>>,
    continuation: Vec<Span<'static>>,
) -> Vec<Line<'static>> {
    if words.is_empty() {
        return Vec::new();
    }
    let width = width.max(4);
    let mut lines = Vec::new();
    let mut spans = prefix;
    let mut used = display_width(&spans);
    let mut has_word = false;
    for word in words {
        let style = style_for(word.flags, color, theme);
        let word_width = UnicodeWidthStr::width(word.text.as_str());
        let space = usize::from(has_word && word.space_before);
        if has_word && used + space + word_width > width {
            lines.push(Line::from(std::mem::take(&mut spans)));
            spans = continuation.clone();
            used = display_width(&spans);
            has_word = false;
        }
        if !has_word && used + word_width > width {
            let available = width.saturating_sub(used).max(1);
            let mut chunk = String::new();
            let mut chunk_width = 0usize;
            for character in word.text.chars() {
                let char_width = UnicodeWidthStr::width(character.to_string().as_str()).max(1);
                if chunk_width + char_width > available && !chunk.is_empty() {
                    spans.push(Span::styled(std::mem::take(&mut chunk), style));
                    lines.push(Line::from(std::mem::take(&mut spans)));
                    spans = continuation.clone();
                    used = display_width(&spans);
                    let next_available = width.saturating_sub(used).max(1);
                    chunk_width = 0;
                    chunk.push(character);
                    chunk_width += char_width;
                    if chunk_width > next_available {
                        spans.push(Span::styled(std::mem::take(&mut chunk), style));
                        lines.push(Line::from(std::mem::take(&mut spans)));
                        spans = continuation.clone();
                        used = display_width(&spans);
                        chunk_width = 0;
                    }
                    continue;
                }
                chunk.push(character);
                chunk_width += char_width;
            }
            if !chunk.is_empty() {
                spans.push(Span::styled(chunk, style));
                used += chunk_width;
                has_word = true;
            }
            continue;
        }
        if has_word && word.space_before {
            spans.push(Span::raw(" "));
            used += 1;
        }
        spans.push(Span::styled(word.text.clone(), style));
        used += word_width;
        has_word = true;
    }
    if has_word || !spans.is_empty() {
        lines.push(Line::from(spans));
    }
    lines
}

fn prefixed(style: Style, text: impl Into<String>) -> Vec<Span<'static>> {
    vec![Span::styled(text.into(), style)]
}

fn leading_spaces(line: &str) -> usize {
    line.chars()
        .take_while(|character| *character == ' ')
        .count()
}

fn list_prefix(rest: &str) -> Option<(String, &str)> {
    for marker in ["- ", "* ", "+ "] {
        if let Some(content) = rest.strip_prefix(marker) {
            return Some(("• ".to_owned(), content));
        }
    }
    let digits = rest
        .chars()
        .take_while(|character| character.is_ascii_digit())
        .count();
    if digits > 0 {
        let after = &rest[digits..];
        if let Some(content) = after.strip_prefix(". ") {
            return Some((format!("{}. ", &rest[..digits]), content));
        }
    }
    None
}

fn inline_words(text: &str, base: InlineFlags) -> Vec<StyledWord> {
    tokenize(parse_inline_segments(text, base))
}

/// Render Markdown source into wrapped styled lines for the given width.
pub fn render(markdown: &str, width: usize, theme: DashboardTheme) -> Vec<Line<'static>> {
    let width = width.max(8);
    let mut lines = Vec::new();
    let mut in_code = false;
    for raw in markdown.lines() {
        let trimmed_end = raw.trim_end();
        if trimmed_end.trim_start().starts_with("```") {
            in_code = !in_code;
            continue;
        }
        if in_code {
            let text = raw.chars().take(width).collect::<String>();
            lines.push(Line::from(Span::styled(
                text,
                Style::new().fg(theme.average),
            )));
            continue;
        }
        let trimmed = trimmed_end.trim();
        if trimmed.is_empty() {
            lines.push(Line::from(""));
            continue;
        }
        if trimmed == "---" || trimmed == "***" || trimmed == "___" {
            lines.push(Line::from(Span::styled(
                "─".repeat(width),
                Style::new().fg(theme.divider),
            )));
            continue;
        }
        let indent = leading_spaces(trimmed_end);
        let indent_text = " ".repeat(indent.min(width / 2));
        let heading_level = trimmed
            .chars()
            .take_while(|character| *character == '#')
            .count();
        if (1..=6).contains(&heading_level) && trimmed.chars().nth(heading_level) == Some(' ') {
            let content = trimmed[heading_level + 1..].trim();
            let color = match heading_level {
                1 => theme.primary,
                2 => theme.highlight,
                _ => theme.average,
            };
            let flags = InlineFlags {
                bold: true,
                ..InlineFlags::default()
            };
            let words = inline_words(content, flags);
            lines.extend(wrap_words(
                &words,
                width,
                theme,
                color,
                Vec::new(),
                Vec::new(),
            ));
            continue;
        }
        if let Some((marker, content)) = list_prefix(trimmed) {
            let prefix_text = format!("{indent_text}{marker}");
            let prefix_width = UnicodeWidthStr::width(prefix_text.as_str());
            let words = inline_words(content, InlineFlags::default());
            lines.extend(wrap_words(
                &words,
                width,
                theme,
                theme.fg,
                prefixed(Style::new().fg(theme.primary), prefix_text),
                vec![Span::raw(
                    " ".repeat(prefix_width.min(width.saturating_sub(2))),
                )],
            ));
            continue;
        }
        if let Some(content) = trimmed.strip_prefix("> ") {
            let flags = InlineFlags {
                italic: true,
                ..InlineFlags::default()
            };
            let words = inline_words(content, flags);
            lines.extend(wrap_words(
                &words,
                width,
                theme,
                theme.muted,
                prefixed(Style::new().fg(theme.divider), "│ "),
                prefixed(Style::new().fg(theme.divider), "│ "),
            ));
            continue;
        }
        let content = trimmed_end.trim_start();
        let words = inline_words(content, InlineFlags::default());
        let prefix = if indent_text.is_empty() {
            Vec::new()
        } else {
            vec![Span::raw(indent_text.clone())]
        };
        let continuation = if indent_text.is_empty() {
            Vec::new()
        } else {
            vec![Span::raw(indent_text)]
        };
        lines.extend(wrap_words(
            &words,
            width,
            theme,
            theme.fg,
            prefix,
            continuation,
        ));
    }
    lines
}

#[cfg(test)]
#[path = "markdown_ut.rs"]
mod tests;
