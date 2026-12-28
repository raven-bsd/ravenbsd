// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;
use raven_fb::{PixelFormat, ScreenBuffer, TextConsole};
use std::time::{Duration, Instant};

fn until(condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !condition() {
        assert!(Instant::now() < deadline, "repaint worker did not progress");
        std::thread::yield_now();
    }
}

struct Scanout {
    base: usize,
    len: usize,
}

impl Scanout {
    // Tests call only after the worker has parked or while its clean callback is held at PAUSE.
    // No long-lived slice aliases the raw framebuffer owned by the worker.
    fn image(&self) -> Vec<u8> {
        // SAFETY: the test protocols above exclude concurrent scanout writes during this copy.
        unsafe { std::slice::from_raw_parts(self.base as *const u8, self.len) }.to_vec()
    }
    fn len(&self) -> usize {
        self.len
    }
}

fn setup() -> (Scanout, present::ConsoleLayout) {
    let len = 1920 * 1080 * 4;
    let base = Box::into_raw(vec![0u8; len].into_boxed_slice()) as *mut u8 as usize;
    let layout = present::ConsoleLayout::new(1920, 1080).unwrap();
    // The test observes scanout only once the worker has parked, never concurrently.
    // SAFETY: the test leaks a correctly sized allocation and initializes once per process.
    unsafe { output::init(base, 1920, 1080, 1920 * 4, PixelFormat::Rgb888, layout) }.unwrap();
    (Scanout { base, len }, layout)
}

fn start() {
    DEFERRED.store(true, Ordering::SeqCst);
    output::start_deferred().unwrap();
    until(|| sched::BLOCKS.load(Ordering::SeqCst) > 0);
}

#[test]
fn man_man_bulk_writes_parse_immediately_but_repaint_once_per_burst() {
    let (scanout, layout) = setup();
    start();
    let before = PAINTS.load(Ordering::SeqCst);
    let source = include_str!("../../../../docs/man1/man.1");
    let palette = man::palette_from_env_spec(None);
    let page = man::render_page(source, 108, &palette, true, None, Some("xterm-256color")).unwrap();
    output::begin_batch();
    for chunk in page.as_bytes().chunks(31) {
        output::write_text(chunk);
    }
    assert_eq!(
        output::stats().bytes,
        page.len() as u64,
        "parsing was deferred"
    );
    assert_eq!(
        PAINTS.load(Ordering::SeqCst),
        before,
        "producer painted fragments"
    );
    output::end_batch();
    until(|| output::stats().completed_bytes == page.len() as u64);
    until(|| sched::BLOCKS.load(Ordering::SeqCst) >= 2);
    assert_eq!(PAINTS.load(Ordering::SeqCst), before + 1);
    let mut shadow = vec![0; (layout.width * layout.height * 4) as usize];
    let mut screen = ScreenBuffer {
        pixels: &mut shadow,
        width: layout.width,
        height: layout.height,
        pitch: layout.width * 4,
        format: PixelFormat::Rgb888,
    };
    let mut text = TextConsole::with_font(&screen, layout.font).unwrap();
    text.clear(&mut screen).unwrap();
    text.write(&mut screen, page.as_bytes()).unwrap();
    let mut expected = vec![0; scanout.len()];
    let mut target = ScreenBuffer {
        pixels: &mut expected,
        width: 1920,
        height: 1080,
        pitch: 1920 * 4,
        format: PixelFormat::Rgb888,
    };
    present::present(
        &screen,
        &mut target,
        layout,
        text::DirtyRows {
            first: 0,
            last: layout.height - 1,
        },
    )
    .unwrap();
    assert_eq!(scanout.image(), expected);
    let stats = output::stats();
    assert_eq!(stats.bytes, page.len() as u64);
    assert_eq!(stats.presents, 1);
    println!(
        "man man: bytes={} writes={} presents={} parse_ns={} snapshot_ns={} paint_ns={} cleaned_bytes={}",
        stats.bytes,
        stats.writes,
        stats.presents,
        stats.parse_ns,
        stats.snapshot_ns,
        stats.paint_ns,
        CLEANED.load(Ordering::SeqCst)
    );
}

#[test]
fn idle_worker_sleeps_and_split_synchronized_update_is_not_exposed() {
    let (scanout, _) = setup();
    start();
    let before = scanout.image();
    let paints = PAINTS.load(Ordering::SeqCst);
    let sleeps = sched::SLEEPS.load(Ordering::SeqCst);
    for byte in b"\x1b[?2026h\r\x1b[Jraven$ man man" {
        output::write_text(&[*byte]);
    }
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(scanout.image(), before);
    assert_eq!(PAINTS.load(Ordering::SeqCst), paints);
    output::write_text(b"\x1b[?2026l");
    until(|| {
        output::stats().completed_bytes
            == b"\x1b[?2026h\r\x1b[Jraven$ man man\x1b[?2026l".len() as u64
    });
    until(|| sched::BLOCKS.load(Ordering::SeqCst) >= 2);
    let sleeps_after = sched::SLEEPS.load(Ordering::SeqCst);
    assert!(sleeps_after > sleeps);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        sched::SLEEPS.load(Ordering::SeqCst),
        sleeps_after,
        "idle polling"
    );
}

#[test]
fn terminal_writers_progress_during_a_stalled_physical_paint_and_are_not_lost() {
    let (scanout, layout) = setup();
    start();
    let before = PAINTS.load(Ordering::SeqCst);
    *PAUSE.0.lock().unwrap() = true;
    output::write_text(b"first frame");
    until(|| PAINTS.load(Ordering::SeqCst) == before + 1);
    assert!(!output::detach(), "in-flight scanout is still owned");
    let first = scanout.image();
    let (sent, received) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        output::write_text(b"\rsecond frame\x1b[K");
        sent.send(output::stats().bytes).unwrap();
    });
    assert_eq!(
        received.recv_timeout(Duration::from_secs(1)).unwrap(),
        b"first frame\rsecond frame\x1b[K".len() as u64
    );
    assert_eq!(
        scanout.image(),
        first,
        "writer modified the in-flight scanout"
    );
    *PAUSE.0.lock().unwrap() = false;
    PAUSE.1.notify_all();
    until(|| output::stats().completed_bytes == b"first frame\rsecond frame\x1b[K".len() as u64);
    until(|| sched::BLOCKS.load(Ordering::SeqCst) >= 2);
    let mut shadow = vec![0; (layout.width * layout.height * 4) as usize];
    let mut source = ScreenBuffer {
        pixels: &mut shadow,
        width: layout.width,
        height: layout.height,
        pitch: layout.width * 4,
        format: PixelFormat::Rgb888,
    };
    let mut text = TextConsole::with_font(&source, layout.font).unwrap();
    text.clear(&mut source).unwrap();
    text.write(&mut source, b"first frame\rsecond frame\x1b[K")
        .unwrap();
    let mut expected = vec![0; scanout.len()];
    let mut target = ScreenBuffer {
        pixels: &mut expected,
        width: 1920,
        height: 1080,
        pitch: 1920 * 4,
        format: PixelFormat::Rgb888,
    };
    present::present(
        &source,
        &mut target,
        layout,
        text::DirtyRows {
            first: 0,
            last: layout.height - 1,
        },
    )
    .unwrap();
    assert_eq!(scanout.image(), expected);
}

#[test]
fn ordinary_unbatched_bulk_output_coalesces_and_eventually_displays_its_last_prompt() {
    let (scanout, layout) = setup();
    start();
    let source = include_str!("../../../../docs/man1/man.1");
    let palette = man::palette_from_env_spec(None);
    let page = man::render_page(source, 108, &palette, true, None, Some("xterm-256color")).unwrap();
    let bytes = format!("{page}\r\nraven$ ");
    let before = PAINTS.load(Ordering::SeqCst);
    for chunk in bytes.as_bytes().chunks(31) {
        output::write_text(chunk);
    }
    let expected_bytes = bytes.len() as u64;
    assert_eq!(output::stats().bytes, expected_bytes);
    until(|| output::stats().completed_bytes == expected_bytes);
    until(|| sched::BLOCKS.load(Ordering::SeqCst) >= 2);
    let after = PAINTS.load(Ordering::SeqCst);
    assert!(
        after - before < bytes.len().div_ceil(31) / 4,
        "physical painting followed write fragmentation"
    );
    let mut shadow = vec![0; (layout.width * layout.height * 4) as usize];
    let mut source = ScreenBuffer {
        pixels: &mut shadow,
        width: layout.width,
        height: layout.height,
        pitch: layout.width * 4,
        format: PixelFormat::Rgb888,
    };
    let mut text = TextConsole::with_font(&source, layout.font).unwrap();
    text.clear(&mut source).unwrap();
    let mut expected = vec![0; scanout.len()];
    let mut target = ScreenBuffer {
        pixels: &mut expected,
        width: 1920,
        height: 1080,
        pitch: 1920 * 4,
        format: PixelFormat::Rgb888,
    };
    let direct_start = Instant::now();
    let mut direct_presents = 0;
    let mut direct_clean_bytes = 0;
    for chunk in bytes.as_bytes().chunks(31) {
        let dirty = text.write(&mut source, chunk).unwrap();
        if let Some(rows) = present::present(&source, &mut target, layout, dirty).unwrap() {
            direct_presents += 1;
            direct_clean_bytes += (rows.last - rows.first + 1) as u64 * 1920 * 4;
        }
    }
    let direct_ns = direct_start.elapsed().as_nanos();
    assert_eq!(scanout.image(), expected);
    let stats = output::stats();
    assert!(direct_presents > stats.presents * 4);
    println!(
        "unbatched man man: bytes={} writes={} presents={} parse_ns={} snapshot_ns={} paint_ns={} direct_presents={} direct_cpu_ns={} direct_clean_bytes={}",
        stats.bytes,
        stats.writes,
        stats.presents,
        stats.parse_ns,
        stats.snapshot_ns,
        stats.paint_ns,
        direct_presents,
        direct_ns,
        direct_clean_bytes
    );
}

#[test]
fn painter_start_failure_is_reported_and_leaves_the_direct_console_usable() {
    let (_, _) = setup();
    sched::FAIL_SPAWN.store(true, Ordering::SeqCst);
    assert_eq!(
        output::start_deferred(),
        Err(raven_abi::errno::Errno::ENOMEM)
    );
    let before = PAINTS.load(Ordering::SeqCst);
    output::write_text(b"direct after failed spawn");
    assert!(PAINTS.load(Ordering::SeqCst) > before);
    start();
    output::start_deferred().unwrap();
    assert_eq!(sched::SPAWNS.load(Ordering::SeqCst), 1);
}

#[test]
fn panic_uart_output_bypasses_a_terminal_lock_held_by_the_panicking_thread() {
    let uart = Box::leak(vec![0u32; 0x100].into_boxed_slice());
    serial::set_uart(uart.as_mut_ptr() as u64, 48_000_000);
    PANIC_IN_CLEAN.store(true, Ordering::SeqCst);
    let (sent, received) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = setup();
        sent.send(()).unwrap();
    });
    received
        .recv_timeout(Duration::from_secs(1))
        .expect("panic deadlocked on HDMI");
    assert_eq!(
        uart[0],
        u32::from(b'y'),
        "recovery UART did not receive panic output"
    );
}

#[test]
fn typing_cleans_only_the_changed_cells_not_full_width_rows() {
    let (_, _) = setup();
    start();
    let before = CLEANED.load(Ordering::SeqCst);
    output::write_text(b"A");
    until(|| output::stats().completed_bytes == 1);
    until(|| sched::BLOCKS.load(Ordering::SeqCst) >= 2);
    let bytes = CLEANED.load(Ordering::SeqCst) - before;
    assert!(
        bytes > 0 && bytes <= 32 * 32 * 4,
        "cleaned {bytes} bytes for a single glyph and caret"
    );
    assert_eq!(output::stats().bytes, 1);
}

#[test]
fn disjoint_synchronized_edits_do_not_clean_the_space_between_them() {
    let (_, _) = setup();
    start();
    let before = CLEANED.load(Ordering::SeqCst);
    let frame = b"\x1b[?25l\x1b[?2026h\x1b[2;3HA\x1b[25;97HA\x1b[?2026l";
    output::write_text(frame);
    until(|| output::stats().completed_bytes == frame.len() as u64);
    let changed = CLEANED.load(Ordering::SeqCst) - before;
    assert!(
        changed > 0 && changed <= 3 * 16 * 32 * 4,
        "cleaned {changed} bytes"
    );
    let before = CLEANED.load(Ordering::SeqCst);
    let repeated = b"\x1b[?2026h\x1b[2;3HA\x1b[25;97HA\x1b[?2026l";
    output::write_text(repeated);
    until(|| output::stats().completed_bytes == (frame.len() + repeated.len()) as u64);
    assert_eq!(CLEANED.load(Ordering::SeqCst), before);
}

#[test]
fn handoff_during_an_open_synchronized_update_waits_for_its_completed_image() {
    let (scanout, layout) = setup();
    let before = scanout.image();
    output::write_text(b"\x1b[?2026h\r\x1b[Jraven$ unfinished");
    start();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(scanout.image(), before);
    output::write_text(b"\x1b[?2026l");
    until(|| output::stats().completed_bytes == b"\x1b[?2026l".len() as u64);
    let mut shadow = vec![0; (layout.width * layout.height * 4) as usize];
    let mut source = ScreenBuffer {
        pixels: &mut shadow,
        width: layout.width,
        height: layout.height,
        pitch: layout.width * 4,
        format: PixelFormat::Rgb888,
    };
    let mut text = TextConsole::with_font(&source, layout.font).unwrap();
    text.clear(&mut source).unwrap();
    let dirty = text
        .write(
            &mut source,
            b"\x1b[?2026h\r\x1b[Jraven$ unfinished\x1b[?2026l",
        )
        .unwrap();
    let mut expected = vec![0; scanout.len()];
    let mut target = ScreenBuffer {
        pixels: &mut expected,
        width: 1920,
        height: 1080,
        pitch: 1920 * 4,
        format: PixelFormat::Rgb888,
    };
    present::present(&source, &mut target, layout, dirty).unwrap();
    assert_eq!(scanout.image(), expected);
}

#[test]
fn an_unavailable_display_keeps_the_real_serial_path_uart_only() {
    let uart = Box::leak(vec![0u32; 0x100].into_boxed_slice());
    serial::set_uart(uart.as_mut_ptr() as u64, 48_000_000);
    output::start_deferred().unwrap();
    assert_eq!(sched::SPAWNS.load(Ordering::SeqCst), 0);
    let mut writer = serial::Serial;
    std::fmt::Write::write_str(&mut writer, "UART only").unwrap();
    assert_eq!(uart[0], u32::from(b'y'));
}

#[test]
fn runtime_uart_irq_wakes_blocked_writer_and_preserves_rx() {
    use raven_abi::errno::Errno;
    use serial::tx;
    let uart = Box::leak(vec![0u32; 0x100].into_boxed_slice());
    serial::set_uart(uart.as_mut_ptr() as u64, 48_000_000);
    tx::start();
    assert!(!tx::active(), "unrouted UART needs the direct path");
    arch::console::IRQ.store(153, Ordering::Release);
    serial::enable_rx_interrupt();
    tx::start();
    assert!(tx::active());
    uart[0x18 / 4] = 1 << 5; // TXFF
    for _ in 0..4 {
        assert_eq!(tx::submit(&[b'a'; 4096]), Ok(true));
    }
    assert_eq!(uart[0x38 / 4], 0x70);
    serial::disable_rx_interrupt();
    assert_eq!(uart[0x38 / 4], 0x20);
    serial::enable_rx_interrupt();
    tx::diagnostic(b"omitted\n");
    assert_eq!(tx::submit(b"no room"), Ok(false));
    sched::KICK.store(true, Ordering::Release);
    assert_eq!(tx::wait_for_space(7), Err(Errno::EINTR));
    let writer = std::thread::spawn(|| tx::wait_for_space(4096));
    until(|| sched::BLOCKS.load(Ordering::Acquire) != 0);
    uart[0x18 / 4] = 0;
    uart[0x40 / 4] = 0x70; // all three masked causes
    for _ in 0..256 {
        tx::handle_irq();
        assert_eq!(uart[0x44 / 4], 0x20, "ack only TX");
    }
    assert_eq!(writer.join().unwrap(), Ok(()));
    assert_eq!(tx::wait_for_space(4096), Ok(()));
    assert_eq!(tx::submit(b"last\n"), Ok(true));
    tx::finish();
    assert_eq!(uart[0], u32::from(b'\n'));
    assert_eq!(uart[0x38 / 4], 0x50);
    uart[0x40 / 4] = 0x10;
    tx::handle_irq();
    assert_eq!(&tx::counters()[..6], &[16389, 16390, 16384, 1, 8, 256]);
    assert_eq!(tx::submit(b"late"), Err(Errno::EIO));
}

fn expected_full_screen(layout: &present::ConsoleLayout, bytes: &[u8]) -> Vec<u8> {
    let mut logical = vec![0u8; (layout.width * layout.height * 4) as usize];
    let mut screen = ScreenBuffer {
        pixels: &mut logical,
        width: layout.width,
        height: layout.height,
        pitch: layout.width * 4,
        format: PixelFormat::Rgb888,
    };
    let mut text = TextConsole::with_font(&screen, layout.font).unwrap();
    text.clear(&mut screen).unwrap();
    text.write(&mut screen, bytes).unwrap();
    let width = layout.width + 2 * layout.x;
    let height = layout.height + 2 * layout.y;
    let mut pixels = vec![0u8; (width * height * 4) as usize];
    let mut target = ScreenBuffer {
        pixels: &mut pixels,
        width,
        height,
        pitch: width * 4,
        format: PixelFormat::Rgb888,
    };
    present::present(
        &screen,
        &mut target,
        *layout,
        text::DirtyRows {
            first: 0,
            last: layout.height - 1,
        },
    )
    .unwrap();
    pixels
}

fn wait_until_completed(bytes: u64) {
    until(|| output::stats().completed_bytes == bytes);
    until(|| sched::BLOCKS.load(Ordering::SeqCst) >= 2);
}

#[test]
fn display_change_rebinds_worker_without_writing_old_scanout() {
    let (old, _) = setup();
    start();
    assert!(output::detach());
    let before = old.image();
    output::write_text(b"disconnected");
    let (w, h) = (1280, 720);
    let len = (w * h * 4) as usize;
    let base = Box::into_raw(vec![0u8; len].into_boxed_slice()) as *mut u8 as usize;
    let layout = present::ConsoleLayout::new(w, h).unwrap();
    // SAFETY: the previous console detached and the new allocation is leaked.
    unsafe { output::init(base, w, h, w * 4, PixelFormat::Rgb888, layout) }.unwrap();
    let bytes = b"\x1b[?25lreconnected";
    output::write_text(bytes);
    wait_until_completed(bytes.len() as u64);
    assert_eq!(old.image(), before);
    assert_eq!(
        Scanout { base, len }.image(),
        expected_full_screen(&layout, bytes)
    );
}

#[test]
fn deferred_incremental_redraw_cleans_only_the_changed_cell() {
    let (scanout, layout) = setup();
    start();
    output::write_text(b"\x1b[?25lhello\x1b[10;20H");
    wait_until_completed(b"\x1b[?25lhello\x1b[10;20H".len() as u64);
    let before = CLEANED.load(Ordering::SeqCst);
    output::write_text(b"X");
    wait_until_completed(b"\x1b[?25lhello\x1b[10;20HX".len() as u64);
    let cleaned = CLEANED.load(Ordering::SeqCst) - before;
    let cell_bytes = layout.font.width() * layout.font.height() * 4;
    assert_eq!(cleaned, cell_bytes);
    assert_eq!(
        scanout.image(),
        expected_full_screen(&layout, b"\x1b[?25lhello\x1b[10;20HX")
    );
}

#[test]
fn deferred_scrolling_and_alternate_screen_match_direct_cell_rendering() {
    let (scanout, layout) = setup();
    start();
    let mut transcript = b"\x1b[?25lprimary shell\r\n".to_vec();
    for i in 0..70 {
        transcript.extend_from_slice(format!("line-{i:02} scrolling text\r\n").as_bytes());
    }
    output::write_text(&transcript);
    wait_until_completed(transcript.len() as u64);
    let primary = scanout.image();
    assert_eq!(primary, expected_full_screen(&layout, &transcript));
    let primary_bytes = transcript.len() as u64;

    let alternate =
        b"\x1b[?1049h\x1b[2J\x1b[4;5Halternate \xe2\x96\x88\xe2\xa0\x81\x1b[1;31mred\x1b[0m";
    output::write_text(alternate);
    let total = primary_bytes + alternate.len() as u64;
    wait_until_completed(total);
    assert_ne!(scanout.image(), primary);

    output::write_text(b"\x1b[?1049l");
    let total = total + b"\x1b[?1049l".len() as u64;
    wait_until_completed(total);
    assert_eq!(scanout.image(), primary);
    assert_eq!(output::stats().presents, 3);
}
