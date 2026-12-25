// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use ratatui::style::Modifier;

use super::render;
use crate::theme::DashboardTheme;

fn plain(lines: &[ratatui::text::Line<'static>]) -> Vec<String> {
    lines
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect()
        })
        .collect()
}

#[test]
fn headings_bold_code_and_lists_render_with_semantic_styles() {
    let theme = DashboardTheme::default();
    let lines = render(
        "# logd\n\n## What is this service doing?\n\n**Kernel** log sink with `log:` scheme.\n\n- one\n- two\n",
        40,
        theme,
    );
    let text = plain(&lines);
    assert_eq!(text[0], "logd");
    assert_eq!(text[2], "What is this service doing?");
    assert!(
        text[4].contains("Kernel log sink with log: scheme."),
        "{text:?}"
    );
    assert!(
        text.iter().any(|line| line.starts_with("• one")),
        "{text:?}"
    );
    let heading = &lines[0].spans[0];
    assert_eq!(heading.style.fg, Some(theme.primary));
    assert!(heading.style.add_modifier.contains(Modifier::BOLD));
    let body_bold = lines[4]
        .spans
        .iter()
        .find(|span| span.content.contains("Kernel"))
        .expect("bold span");
    assert!(body_bold.style.add_modifier.contains(Modifier::BOLD));
    let body_code = lines[4]
        .spans
        .iter()
        .find(|span| span.content.contains("log:"))
        .expect("code span");
    assert_eq!(body_code.style.fg, Some(theme.average));
}

#[test]
fn long_paragraphs_wrap_inside_the_overlay_width() {
    let theme = DashboardTheme::default();
    let lines = render(
        "This is a long service description that must wrap cleanly inside a narrow document overlay.",
        24,
        theme,
    );
    let text = plain(&lines);
    assert!(text.len() > 1, "{text:?}");
    for line in text {
        assert!(
            unicode_width::UnicodeWidthStr::width(line.as_str()) <= 24,
            "line too wide: {line:?}"
        );
    }
}
