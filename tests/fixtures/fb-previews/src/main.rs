// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host-rendered framebuffer preview generator.
//!
//! Each preview is rendered through the production RavenBSD renderers:
//! * boot/login: `raven-boot-console` text -> `raven-fb::TextConsole` -> `present`;
//! * Raven Setup: `raven_setup_tui::render::draw` -> Crossterm ANSI -> `raven-fb::TextConsole`;
//! * rtop: `rtop::preview_ansi_frame` (production `ui::render`) -> `raven-fb::TextConsole`;
//! * Unicode coverage: `TextConsole` with the native Terminus 12x24 / 8x16 / 10x20 strikes.
//!
//! The PNGs are lossless framebuffer pixels. Enlarged files are exact integer
//! nearest-neighbour crops of the same pixels. They are host artifacts, not monitor captures.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate, EnterAlternateScreen};
use ratatui::Terminal;
use ratatui::TerminalOptions;
use ratatui::Viewport;
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use raven_fb::present::{ConsoleLayout, present};
use raven_fb::{DirtyRows, PixelFormat, ScreenBuffer, TextConsole};
use raven_preview::RgbImage;
use raven_setup::auth::{Caller, Grant, Permission};
use raven_setup::control::{ControlConfig, ControlPlane};
use raven_setup::registry::SetupModule;
use raven_setup::sdk::ModuleManifest;
use raven_setup_tui::app::App;
use raven_setup_tui::theme::DashboardTheme;
use raven_setup_tui::view::ClientCapabilities;

fn main() -> Result<(), String> {
    // Preview artifacts intentionally exercise the full colour theme even when the host shell
    // has NO_COLOR set for interactive command output.
    crossterm::style::Colored::set_ansi_color_disabled(false);
    let out = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("docs/previews/fb-console"));
    std::fs::create_dir_all(&out).map_err(|error| format!("{}: {error}", out.display()))?;

    for (width, height) in [(1920u32, 1080u32), (1024, 600), (1280, 720)] {
        let layout = ConsoleLayout::new(width, height).ok_or("console layout")?;
        let suffix = format!("{width}x{height}");

        let boot = render_boot(&layout, width, height)?;
        emit(
            &out,
            &format!("boot-login-{suffix}"),
            &boot,
            &[(
                "crop-3x",
                (
                    layout.x,
                    layout.y,
                    layout.width.min(528),
                    layout.height.min(330),
                ),
                3,
            )],
        )?;

        let setup_ansi = render_setup_ansi(&layout)?;
        let setup = replay(&layout, width, height, &setup_ansi)?;
        emit(
            &out,
            &format!("raven-setup-{suffix}"),
            &setup,
            &[
                (
                    "tree-3x",
                    (
                        layout.x,
                        layout.y,
                        layout.width.min(480),
                        layout.height.min(360),
                    ),
                    3,
                ),
                (
                    "footer-3x",
                    (
                        layout.x,
                        layout.y + layout.height.saturating_sub(120),
                        layout.width.min(720),
                        layout.height.min(120),
                    ),
                    3,
                ),
            ],
        )?;

        let rtop_ansi = raven_rtop::preview_ansi_frame(
            u16::try_from(layout.columns()).map_err(|_| "columns overflow")?,
            u16::try_from(layout.rows()).map_err(|_| "rows overflow")?,
            false,
        );
        let rtop = replay(&layout, width, height, &rtop_ansi)?;
        emit(
            &out,
            &format!("rtop-{suffix}"),
            &rtop,
            &[(
                "processes-3x",
                (
                    layout.x + layout.width / 4,
                    layout.y + layout.height / 2,
                    (layout.width * 3 / 4).min(640),
                    (layout.height / 2).min(260),
                ),
                3,
            )],
        )?;

        let unicode = render_unicode(&layout, width, height)?;
        emit(
            &out,
            &format!("unicode-pseudographic-{suffix}"),
            &unicode,
            &[(
                "box-3x",
                (
                    layout.x,
                    layout.y,
                    layout.width.min(720),
                    layout.height.min(240),
                ),
                3,
            )],
        )?;
    }

    let readme = out.join("README.md");
    std::fs::write(
        &readme,
        "<!-- SPDX-License-Identifier: BSD-3-Clause -->\n\
         <!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->\n\n\
         # RavenBSD framebuffer previews\n\n\
         Host-rendered framebuffer artifacts from the production `raven-fb` text renderer\n\
         and native Terminus 4.49.1 strikes (12x24 at 1920x1080, 8x16 at 1024x600,\n\
         and 10x20 at 1280x720, all native 1:1 pixels in a centered whole-cell grid). Each unscaled PNG\n\
         is a lossless copy of the framebuffer layout pixels; `*-3x.png` files are exact integer\n\
         nearest-neighbour crops of those same pixels. They are software previews, not physical\n\
         HDMI monitor captures.\n\n\
         Regenerate with:\n\n\
         `cargo run --manifest-path tests/fixtures/fb-previews/Cargo.toml -- docs/previews/fb-console`\n",
    )
    .map_err(|error| format!("{}: {error}", readme.display()))?;
    Ok(())
}

type CropSpec<'a> = (&'a str, (u32, u32, u32, u32), u32);

fn emit(dir: &Path, stem: &str, image: &RgbImage, crops: &[CropSpec<'_>]) -> Result<(), String> {
    let unscaled = dir.join(format!("{stem}.png"));
    let Some((suffix, crop, scale)) = crops.first() else {
        return image
            .write_png(&unscaled)
            .map_err(|error| format!("{}: {error}", unscaled.display()));
    };
    let enlarged = dir.join(format!("{stem}-{suffix}.png"));
    image.write_png_and_crop(&unscaled, *crop, *scale, &enlarged)?;
    for (suffix, crop, scale) in crops.iter().skip(1) {
        let cropped = image.crop(crop.0, crop.1, crop.2, crop.3)?;
        let scaled = cropped.nearest_neighbour(*scale)?;
        let path = dir.join(format!("{stem}-{suffix}.png"));
        scaled
            .write_png(&path)
            .map_err(|error| format!("{}: {error}", path.display()))?;
    }
    Ok(())
}

fn replay(
    layout: &ConsoleLayout,
    physical_width: u32,
    physical_height: u32,
    commands: &[u8],
) -> Result<RgbImage, String> {
    let mut pixels = vec![0u8; (layout.width * layout.height * 4) as usize];
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width: layout.width,
        height: layout.height,
        pitch: layout.width * 4,
        format: PixelFormat::Rgb888,
    };
    let mut console =
        TextConsole::with_font(&screen, layout.font).map_err(|error| format!("{error:?}"))?;
    console
        .clear(&mut screen)
        .map_err(|error| format!("{error:?}"))?;
    for chunk in commands.chunks(7) {
        console
            .write(&mut screen, chunk)
            .map_err(|error| format!("{error:?}"))?;
    }
    present_with_physical(layout, &screen, physical_width, physical_height)
}

fn present_with_physical(
    layout: &ConsoleLayout,
    source: &ScreenBuffer<'_>,
    physical_width: u32,
    physical_height: u32,
) -> Result<RgbImage, String> {
    if physical_width < layout.x + layout.width || physical_height < layout.y + layout.height {
        return Err("physical size smaller than layout".to_string());
    }
    let mut scanout = vec![0u8; (physical_width * physical_height * 4) as usize];
    let mut target = ScreenBuffer {
        pixels: &mut scanout,
        width: physical_width,
        height: physical_height,
        pitch: physical_width * 4,
        format: PixelFormat::Rgb888,
    };
    present(
        source,
        &mut target,
        *layout,
        DirtyRows {
            first: 0,
            last: layout.height - 1,
        },
    )
    .map_err(|error| format!("{error:?}"))?;
    RgbImage::from_rgb888(
        &scanout,
        physical_width,
        physical_height,
        physical_width * 4,
    )
}

fn render_boot(
    layout: &ConsoleLayout,
    physical_width: u32,
    physical_height: u32,
) -> Result<RgbImage, String> {
    let mut pixels = vec![0u8; (layout.width * layout.height * 4) as usize];
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width: layout.width,
        height: layout.height,
        pitch: layout.width * 4,
        format: PixelFormat::Rgb888,
    };
    let mut console =
        TextConsole::with_font(&screen, layout.font).map_err(|error| format!("{error:?}"))?;
    console
        .clear(&mut screen)
        .map_err(|error| format!("{error:?}"))?;
    let mut transcript = String::new();
    let mut boot = raven_boot_console::Console::with_columns(layout.columns() as usize);
    boot.ascii = true;
    boot.heading(&mut transcript).map_err(|e| e.to_string())?;
    for (ms, body) in [
        (120, &b"kernel: RavenBSD"[..]),
        (670, &b"consd: ready"[..]),
        (1230, &b"getty: ready"[..]),
    ] {
        boot.diagnostic(&mut transcript, ms, body)
            .map_err(|e| e.to_string())?;
    }
    boot.finish(&mut transcript).map_err(|e| e.to_string())?;
    transcript.push_str("\r\nWelcome to RavenBSD 0.1 aarch64\r\n\r\nlogin: ");
    console
        .write(&mut screen, transcript.as_bytes())
        .map_err(|error| format!("{error:?}"))?;
    present_with_physical(layout, &screen, physical_width, physical_height)
}

fn create_demo_app() -> Result<App, String> {
    let work = std::env::current_dir()
        .map_err(|error| error.to_string())?
        .join("build/fixtures/fb-previews/setup-work");
    let journal = work.join("journal");
    std::fs::create_dir_all(&journal).map_err(|error| error.to_string())?;
    let theme = work.join("etc/raven/theme.toml");
    let mut config = ControlConfig::new(&journal);
    config.theme_path = theme.clone();
    let mut plane = ControlPlane::new(config).map_err(|error| error.to_string())?;
    let module_theme = theme.clone();
    plane
        .register_builtin_module(
            raven_module_appearance::manifest(),
            Box::new(move |_manifest: &ModuleManifest| {
                Ok(Box::new(raven_module_appearance::AppearanceModule::new(
                    module_theme.clone(),
                )) as Box<dyn SetupModule>)
            }),
        )
        .map_err(|error| error.to_string())?;
    let caller = Caller::new("preview");
    plane
        .policy_mut()
        .grant("preview", Grant::class("*", Permission::ALL));
    raven_setup_tui::demo::install_demo_modules(&mut plane);
    let mut app = App::new(
        plane,
        caller,
        ClientCapabilities::tui(),
        DashboardTheme::default(),
    );
    app.open_page("appearance", "themes")
        .map_err(|error| error.message)?;
    Ok(app)
}

fn render_setup_ansi(layout: &ConsoleLayout) -> Result<Vec<u8>, String> {
    let mut app = create_demo_app()?;
    let area = Rect::new(
        0,
        0,
        u16::try_from(layout.columns()).map_err(|_| "columns overflow")?,
        u16::try_from(layout.rows()).map_err(|_| "rows overflow")?,
    );
    let mut backend = CrosstermBackend::new(Vec::new());
    crossterm::execute!(
        backend,
        EnterAlternateScreen,
        crossterm::cursor::Hide,
        BeginSynchronizedUpdate
    )
    .map_err(|error| error.to_string())?;
    let mut terminal = Terminal::with_options(
        backend,
        TerminalOptions {
            viewport: Viewport::Fixed(area),
        },
    )
    .map_err(|error| error.to_string())?;
    terminal
        .draw(|frame| {
            raven_setup_tui::render::draw(frame.area(), frame.buffer_mut(), &mut app);
        })
        .map_err(|error| error.to_string())?;
    crossterm::execute!(terminal.backend_mut(), EndSynchronizedUpdate)
        .map_err(|error| error.to_string())?;
    Ok(terminal.backend().writer().clone())
}

fn render_unicode(
    layout: &ConsoleLayout,
    physical_width: u32,
    physical_height: u32,
) -> Result<RgbImage, String> {
    let mut pixels = vec![0u8; (layout.width * layout.height * 4) as usize];
    let mut screen = ScreenBuffer {
        pixels: &mut pixels,
        width: layout.width,
        height: layout.height,
        pitch: layout.width * 4,
        format: PixelFormat::Rgb888,
    };
    let mut console =
        TextConsole::with_font(&screen, layout.font).map_err(|error| format!("{error:?}"))?;
    console
        .clear(&mut screen)
        .map_err(|error| format!("{error:?}"))?;
    let mut text = String::from("\x1b[?25l");
    let columns = layout.width as usize / layout.font.width();
    let box_chars: Vec<char> = (0x2500..=0x257f).filter_map(char::from_u32).collect();
    let block_chars: Vec<char> = (0x2580..=0x259f).filter_map(char::from_u32).collect();
    let braille: Vec<char> = (0x2800..=0x28ff).filter_map(char::from_u32).collect();
    let push_line = |text: &mut String, line: &str| {
        text.push_str(line);
        text.push_str("\r\n");
    };
    push_line(
        &mut text,
        &format!(
            "Terminus 4.49.1 native {}x{} Unicode / pseudographic coverage (1:1 pixels)",
            layout.font.width(),
            layout.font.height()
        ),
    );
    push_line(&mut text, "");
    push_line(
        &mut text,
        "Box Drawing U+2500..U+257F (all 128 code points)",
    );
    for chunk in box_chars.chunks(columns.min(64)) {
        push_line(&mut text, &chunk.iter().collect::<String>());
    }
    push_line(
        &mut text,
        "Block Elements U+2580..U+259F (native + 1/8 fallbacks)",
    );
    push_line(&mut text, &block_chars.iter().collect::<String>());
    push_line(&mut text, "Braille U+2800..U+28FF (all 256 native glyphs)");
    for chunk in braille.chunks(columns.min(128)) {
        push_line(&mut text, &chunk.iter().collect::<String>());
    }
    push_line(
        &mut text,
        "Rounded/mixed joins: ╭─┬─╮ ╰─┴─╯ ├─┼─┤ ┌─┐ └─┘ ╔═╦═╗ ╚═╩═╝",
    );
    push_line(
        &mut text,
        "┌───────────┬───────────┐ ╭───────────┬───────────╮",
    );
    push_line(
        &mut text,
        "│ mixed box │ 1:1 joins │ │ rounded   │ joins     │",
    );
    push_line(
        &mut text,
        "└───────────┴───────────┘ ╰───────────┴───────────╯",
    );
    push_line(
        &mut text,
        "UI icons/arrows: ▣ ▸ ▾ ◆ ■ ▶ ▲ ▼ ☐ ☑ ⚙ ↑ ↓ ← → • … · — ‹ › ─ │ ┃ ├ ╭ ╮ ╰ ╯ ╱",
    );
    push_line(&mut text, "Latin/Greek/Cyrillic: é ü ñ Ł Ω α β π Ж Ю");
    push_line(
        &mut text,
        "Unsupported CJK uses consistent replacement: 中 🐍 -> ?",
    );
    let _ = write!(text, "\x1b[0m");
    console
        .write(&mut screen, text.as_bytes())
        .map_err(|error| format!("{error:?}"))?;
    present_with_physical(layout, &screen, physical_width, physical_height)
}
