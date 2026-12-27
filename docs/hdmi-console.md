<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->

# Pi 4 HDMI text console (HDMI1)

Status: **the previous board images failed display acceptance (tiny text, clipped edges,
damaged cursor and flicker). Host/QEMU results do not override those failures.** This is a firmware linear display buffer
rendered as a text console. It is not GPU/DRM, has no acceleration and makes no claim about a
monitor result.

## Current display correction

The current path differs from the original HDMI1 design described below:

* Query the firmware's **configured physical geometry**, not a separately parsed EDID mode.
  Keep physical/virtual sizes equal, explicitly set virtual offsets to zero and ignore alpha.
* Embed native Terminus Font 4.49.1 bitmap strikes (regular and bold) built from the
  unmodified OFL-licensed BDF files by `crates/raven-fb/fontgen/mod.rs`. The selected native
  strikes are 6x12, 8x16, 10x20, 12x24 and 16x32; no other sizes are embedded. The original
  archive SHA-256, provenance and `OFL.TXT` are kept in `crates/raven-fb/terminus/`, and the
  release archive is pinned in the verified source cache.
* `raven_fb::present::ConsoleLayout` selects a native strike from the physical geometry with
  no runtime configuration and uses **native 1:1 pixels** (`scale = 1`) in the maximum whole-cell
  grid. There is no mandatory 5% margin: only the unavoidable sub-cell remainder is centered.
  1024x600 selects 8x16 (128x37 cells, 1024x592 at origin 0,4), 1920x1080 selects 12x24
  (160x45 cells, full screen), 1280x720 selects 10x20 (128x36 cells), 1024x768 selects 10x20
  (102x38), 800x600 selects 8x16 (100x37), 640x480 selects 6x12 (106x40), and 3840x2160
  selects 16x32 (240x67). Every glyph bitmap pixel maps directly to one framebuffer pixel: no
  anti-aliasing, blending, bilinear/bicubic resampling, synthetic stretching or fractional
  placement is used. The kernel and getty share this layout, so the PTY, boot formatter and TUI
  dimensions all agree with the cells actually shown on HDMI. Optional overscan compensation can
  still be expressed with an explicit inset `ConsoleLayout` (`x`/`y`), and the generic pixel
  presenter still supports explicit integer replication for callers that request it. The old
  1920x1080 software-pixel cap is replaced by a bounded native cell grid (up to 3840x2160 layout
  and 32,768 cells per screen); larger physical displays get a centered bounded native grid.
* The font interface is font-agnostic (`ConsoleFont`/`BitmapFont`, chosen per layout and passed
  into `TextConsole::with_font`); regular and bold faces are selected by SGR bold. The renderer
  uses native Terminus pixels for Latin extended, Greek, Cyrillic, box drawing, block elements,
  braille, arrows and Powerline code points. Small procedural fallbacks fill the upstream gaps:
  box dashes U+2504..U+2507 and U+254C..U+254F aligned to native box strokes, upper/right
  one-eighth blocks U+2594/U+2595, UI icons U+25A3/U+25B8/U+25BE/U+2610..U+2612/U+2699, and
  fallback Powerline shapes if a future font lacks them. Every unsupported code point uses the
  same `?` replacement glyph; box/block joins were verified across adjacent and mixed cells.
* NetBSD VT100 semantics retain CSI counts, delayed wrapping, non-erasing backspace,
  save/restore, erase ranges and a reversible cell-inversion cursor.
* Brush and `rtop` bracket VT redraws with DEC synchronized output (`CSI ?2026 h/l`).
  The framebuffer parser retains this state and partial UTF-8 across arbitrary writes.
  The native Terminus map and procedural fallbacks cover the dashboard's fixed-width box
  drawing, blocks, braille, arrows, icons and Powerline separators. The alternate screen
  preserves the primary cell grid and cursor by swapping logical grids, not pixel copies.
* Logical terminal cells are authoritative. The console retains primary and alternate cell
  grids, tracks dirty cells selectively, and uses bounded static early cell storage before the
  heap exists. The deferred worker snapshots only the bounded dirty-cell change set, compares it
  with a compact last-presented logical cell grid to discard transient changes, then rasterizes
  changed cells directly into the physical framebuffer outside the terminal lock, coalescing
  contiguous cells into cleaned spans with one barrier per completed presentation. There is no
  `SHADOW`, pixel `snapshot`, pixel `previous`, or `primary_pixels` full-screen software buffer.
  Synchronized output still exposes only the completed image; this is **not** a vsync/page-flip
  guarantee. A 64-KiB update limit prevents an unterminated writer from holding presentation
  forever.
* The mailbox property buffer owns complete 64-byte cache lines; invalidating a response must
  not discard dirty neighboring kernel state.

Regression checks include native pixel-exact glyph rows, intact remainder/pitch padding/last
cell, 1:1 presentation for normal layouts, full-cell geometry selection, golden pixel agreement
with the previous renderer at identical geometry, dirty-cell snapshots and scrolling/cursor/
alternate-screen restoration, the real boot timestamp formatter and complete greeting, and no
intermediate erased frame for 1-, 7-, 256- and 4096-byte transport splits. Font tests
cover BDF conversion, lookup, regular/bold
selection, complete box/block/braille coverage, procedural fallbacks and pixel joins between
adjacent/mixed box cells. Brush's actual renderer is replayed through `raven-fb` and compared
pixel-by-pixel and cursor-by-cursor against its VT100 reference, including typing, movement,
deletion, history-shaped replacement, completion and multi-row input. Raven Setup's footer is
replayed through Crossterm and `raven-fb` to verify all Unicode hints use supported glyphs and
that incremental footer redraws leave no stale cells (the old 8x16 table rendered missing
`↑ ↓ •` and gear hints as `?`; the footer renderer also explicitly clears reused footer rows).

The host checker emits synthetic 720p, 1080p and UHD PPMs.
The preview generator (`tests/fixtures/fb-previews`) emits lossless unscaled PNGs and exact
integer nearest-neighbour 3x crops of actual boot/login, Raven Setup, rtop and Unicode coverage
frames at 1920x1080, 1024x600 and 1280x720 under `docs/previews/fb-console/`. These are host-rendered software previews, not
monitor captures. Physical readability, HDMI/display scaling, cropping and UART integrity still
require board acceptance. Keep previous images and failed-board reports as evidence.

**Sections below record the original HDMI1 implementation and donor research; where they
describe fixed 8x16 physical cells, EDID-query selection, a direct blitter or a caret cursor,
the current behavior above supersedes them.**

## 1. Scope and boundary

The owner requires a monitor plugged into the Pi 4 to show boot/login text. HDMI1/FB1 deliver:

* a deterministic 32 bpp firmware display buffer in `config.txt`, with the display mode left
  to the monitor's EDID preferred timing rather than a fixed 720p/1024x768 mode;
* `crates/raven-fb`, a host-tested mailbox property codec (display allocation and EDID preferred
  detailed timing), pixel formats including ANSI 256-colour and truecolour SGR, a crisp 1-bit
  8x16 text blitter, scrolling and a visible full-height caret/underline cursor;
* a Pi 4 kernel early console that queries the firmware for the EDID preferred timing and display
  buffer, mirrors every kernel log line to it and keeps the UART output unconditional;
* FB1's `DEBUG_WRITE` mirror: the consd UART sink used by getty/login also calls
  `arch::aarch64::serial::write_bytes`, which mirrors the same bytes to the HDMI text console
  before the unconditional UART write. This is the login-output path; no second console sink is
  needed;
* the existing `consd` `fb:console` output sink remains an optional userspace fan-out point
  (CON1); a userspace display provider is no longer required for the kernel mirror.

The kernel early console is the boot path. The HDMI screen shows the same byte stream as UART:
kernel banner/log lines and, through FB1, getty/login output. A failed mailbox or display buffer
leaves UART-only operation and the boot/login gate unchanged. This document does not fake a
monitor transcript; the physical panel and USB keyboard are UI1 board evidence.

E-Ink keeps its `Canvas` terminology in `raven-eink`. The HDMI path uses **display buffer** /
**HDMI console** and does not reintroduce a Canvas-style model.

## 2. `config.txt`

`xtask/src/pi.rs` writes the boot partition configuration. HDMI1 keeps only the firmware buffer
depth/alpha and connector defaults and lets the monitor's EDID preferred timing choose the native
pixel mode:

```
framebuffer_depth=32
framebuffer_ignore_alpha=1
hdmi_force_hotplug=1
disable_overscan=1
```

There is deliberately no fixed `framebuffer_width`, `framebuffer_height`, `hdmi_group` or
`hdmi_mode`: forcing a mode such as 1280x720 makes the monitor scale the framebuffer to its
native panel resolution, which blurs the 1-bit 8x16 glyphs. The firmware selects the EDID
preferred mode; the kernel queries the same preferred detailed timing through the mailbox and
requests its framebuffer at that native geometry. If EDID is unavailable or has no detailed
timing, the kernel falls back to 1280x720x32. `hdmi_force_hotplug=1` keeps the HDMI pipeline
enabled when no monitor is sensed at power-on. The existing `enable_uart=1`, `uart_2ndstage=1`,
`dtoverlay=disable-bt`, `init_uart_clock=48000000` and `core_freq=250` lines are unchanged: UART
remains the primary boot and recovery console. `hdmi_safe=1` is deliberately not used because it
forces 640x480.

## 3. Mailbox property flow

The ARM core writes a 16-byte-aligned property buffer physical address to mailbox channel 8 and
reads the same address from the channel-8 FIFO. The Pi 4 mailbox frame is at physical
`0xFE00_B880`; the kernel uses `0x00` (read), `0x18` (status full/empty) and `0x20` (write) through
the HHDM device window.

Message layout (`crates/raven-fb/src/mailbox.rs`):

```
header   size (bytes), code (0)
tag      tag id, value-buffer bytes, request bytes, values/padding
...
end      0
```

HDMI1 first sends a 160-byte property message requesting EDID block 0. The tag payload is 136
bytes: block number, firmware status and the 128-byte EDID base block. The kernel validates the
EDID signature and checksum, skips monitor descriptors (zero pixel clock), and reads the first
detailed timing descriptor's active width as `data[56] | (data[58] & 0xf0) << 4` and active
height as `data[57] | (data[59] & 0xf0) << 4`. The resulting `(width, height)` becomes the
display request geometry; a missing/malformed EDID or a timing-less EDID falls back to 1280x720.

| Tag | Id | Request | Response |
|---|---|---|---|
| `GET_EDID_BLOCK` | `0x00030020` | block number 0, 136-byte payload | block/status plus 128 EDID bytes |

It then reuses the same property buffer for the display allocation message with this fixed order:

| Tag | Id | Request | Response |
|---|---|---|---|
| `SET_PHYSICAL_W_H` | `0x00048003` | width, height | width, height |
| `SET_VIRTUAL_W_H` | `0x00048004` | width, height | width, height |
| `SET_DEPTH` | `0x00048005` | 32 | 32 |
| `SET_PIXEL_ORDER` | `0x00048006` | `1` (RGB) | `1` |
| `ALLOCATE_BUFFER` | `0x00040001` | 4096 alignment | bus base, size |
| `GET_PITCH` | `0x00040008` | none | bytes per row |

The firmware clears the header code to `0x8000_0000` and sets bit 31 of each tag's value length.
A tag without bit 31 is a rejected tag; a malformed/duplicate/missing tag is rejected as a whole.
`ALLOCATE_BUFFER` is the allocation form used here; it is the same property that older
documentation calls `GET_FRAMEBUFFER`. The decoder also validates that `pitch * height` fits the
returned allocation. The successful `fb:` log line includes `mode=edid` or `mode=fallback` so
the selected geometry source is visible on UART.

## 4. Address mapping and cache/barrier rules

The Pi 4 firmware returns the display buffer as a VideoCore bus address in the legacy master view.
For BCM2838 SDRAM the uncached alias starts at `0xC000_0000`; the kernel subtracts that base to get
the ARM physical address, then adds the HHDM base. The Pi 4 entry stub maps the low 2 GiB of RAM
through the HHDM, so the allocation must stay below `0x8000_0000`; otherwise the console logs a
fallback and stays on UART.

Both the property buffer and the display buffer are normal cacheable SDRAM:

1. Build the property message in a static `#[repr(align(16))]` buffer.
2. Clean that buffer to the point of coherency (`dc cvac`) and execute `dsb sy`, so the VideoCore
   sees the message bytes.
3. Ring the mailbox doorbell and poll the status register with a bounded count.
4. Execute `dsb sy` and invalidate the property buffer (`dc ivac`) before decoding the response.
5. After drawing, clean each changed pixel-row range (`dc cvac` over a 64-byte-line span) and
   `dsb sy` before the next scanout. The console returns an inclusive dirty-row range, so the
   kernel does not clean the whole 3 MiB for every log line.
6. Never use a barrier as a substitute for cache maintenance: the doorbell and the display engine
   are DMA masters.

The cache-line size is 64 bytes (Cortex-A72). The kernel reentrancy guard makes a concurrent panic
line skip the HDMI mirror instead of racing the normal console writer; UART output is never
skipped.

## 5. Fallback

| Failure | Behaviour |
|---|---|
| Missing mailbox response / timeout | `fb: mailbox timeout; UART only`, no panic |
| Non-success or malformed property response | `fb: response rejected: ...`, no panic |
| EDID missing, malformed or without detailed timing | `fb: EDID preferred timing unavailable: ...; using fallback mode`, then 1280x720 `mode=fallback` |
| Unsupported depth | `fb: depth <n> unsupported`, no panic |
| Buffer outside the HHDM RAM window | `fb: display buffer outside the mapped RAM window`, no panic |
| Allocation smaller than pitch × height | `fb: response rejected: AllocationTooSmall`, no panic |
| Any later console error | the line was already written to UART; the HDMI write is dropped |

The kernel log writer writes the UART first, then mirrors. A monitor is therefore an extra output,
never a boot dependency.

## 6. Host evidence

`cargo nextest run -p raven-fb` (33 tests):

| Area | Assertions |
|---|---|
| mailbox encode | exact 120-byte display sequence, tag ids, lengths, terminator; 160-byte EDID request with 136-byte payload |
| mailbox decode | successful response, firmware error, missing response bit, missing tag, short allocation; EDID preferred timing, descriptor skip, high-nibble dimensions, bad checksum/status/no timing |
| request validation | short buffer, unsupported depth |
| pixels | depth→format, bytes per pixel, black/white per depth, xterm 256-colour expansion, truecolour channels |
| font | all printable ASCII cells, known glyph, `?` replacement |
| text | clear, glyph, newline, scroll, wrap, backspace, extended SGR foreground/background pixel values, visible caret/underline cursor movement, 16/8-bit white, short screen |

The Pi 4 kernel (`RAVEN_PI4=1 cargo check -p raven-kernel --target
aarch64-unknown-none-softfloat`) compiles the shared crate sources through `#[path]`, so the kernel
has no new Cargo dependency and the host tests exercise the same files.

## 7. Board steps for UI1 (UNVERIFIED)

1. Build `cargo xtask image --arch aarch64 --platform pi4 --profile pi4-release` and flash the
   image. Keep the UART connected.
2. Boot with an HDMI monitor attached and capture the UART transcript. Expect the usual
   `RavenBSD kernel`, `platform:`, `mem:` and login lines on UART.
3. Expect the same kernel lines on the monitor after a short firmware hand-off, starting with the
   `fb: <native-width>x<native-height>x32 pitch=... mode=edid` line (or `mode=fallback` with a
   `fb: EDID preferred timing unavailable: ...` line if the monitor/EDID did not respond).
   Capture the monitor with a photo/video and record the panel model, native resolution and cable.
   On a native-mode panel the 1-bit 8x16 glyphs should be pixel-sharp, `dtrace --help`/shell
   colours should match UART, and the login prompt should show the full-height cursor caret.
4. Boot once without a monitor and once with a monitor hot-plugged after power-on; UART must be
   byte-identical in both cases and the boot/login gate must not regress.
5. FB1's kernel `DEBUG_WRITE` mirror carries `login:`/getty output to HDMI; the real
   panel/keyboard login (and any userspace `fb:console` provider) is UI1 evidence, not HDMI1.

## 8. DR-57 / DR-52 reconciliation

The mailbox tags, response-bit protocol and allocation order were studied in the permissive BSD
donors; no CDDL/GPL code was read or copied. Donor revision: NetBSD
`36eddebcc36cb0775aa2962005b9c05419a6ff01`, FreeBSD
`133344405f532bd54ff3629a77d4c4e062f01fdb`.

| Topic | Illumos finding | BSD file/licence | Linux finding | Decision |
|---|---|---|---|---|
| Mailbox property protocol | No Pi firmware mailbox; no equivalent service | FreeBSD `sys/arm/broadcom/bcm2835/bcm2835_mbox.c` + `bcm2835_mbox_prop.h` (BSD-2-Clause); NetBSD `bcm2835_mbox.c`/`bcm2835_mbox_subr.c` (BSD-2-Clause) | `drivers/firmware/raspberrypi` property API, read-only | Clean-room Rust codec from the documented tag sequence and the BSD error/response rules; no code copied |
| Display buffer allocation | No firmware display buffer | FreeBSD `bcm2835_fb.c` `bcm2835_mbox_fb_init` (BSD-2-Clause) | `simpledrm`/`simpledrmfb` outcome only | Six-tag one-message request; `ALLOCATE_BUFFER` + `GET_PITCH`; no virtual offset/alpha tags because the contract fixes them at defaults |
| Bus address translation | No VideoCore bus | FreeBSD `bcm2835_vcbus.c/h` (BSD-2-Clause) | `linux-rpi` legacy master view, read-only | `vcbus - 0xC0000000` for BCM2838 SDRAM, validated against the HHDM window |
| Text console/blitter | Illumos `wscons`-equivalent terminal is not applicable | NetBSD `bcm2835_genfb.c` (BSD-2-Clause) attaches `genfb`; the 8x16 glyph data is NetBSD `wsfont/bold8x16.h` (public-domain data, BSD-2 file) | fbcon outcome only | First-party blitter/scroll/cursor; glyph table reused from the already-proven E1d font with the same donor notice |
| Cache ownership | No firmware DMA display buffer | FreeBSD `pmap_mapdev` maps the buffer uncached (BSD-2-Clause) | DMA coherent mapping outcome | CPU HHDM mapping is cacheable, so explicit `dc cvac`/`dc ivac` + `dsb sy` around mailbox and scanout |
| `consd` sink | SMF/console fan-out outcome | CON1 first-party `ConsoleOutput` in `userland/servers/consd` | systemd-logind/seat outcome only | FB1 kernel `DEBUG_WRITE` mirror is the primary login path; the `fb:console` sink stays optional for a userspace provider |

## 9. Open inputs

* The live init presentation of the styled screen is K374. The K386 qtest asserts the styled
  screen through the target probe's serial mirror (marked `hdmi-console: styled screen`) and the
  host PPM; the live init's concise boot report remains in the same transcript and is not an
  HDMI-console gap.
* Real-panel native-mode/EDID evidence: the kernel uses the EDID preferred detailed timing and
  falls back to 1280x720 only when EDID is unavailable. A monitor whose EDID preferred timing is
  rejected by the firmware would still need a board record; no fixed `hdmi_mode` is forced.
* A real monitor photo, USB-keyboard login and panel/cable record belong to UI1; the K386 qtest
  never substitutes for them.

## 10. K386 qtest (`hdmi-console`)

`tests/qtest/cases/hdmi-console.toml` boots a minimal test initfs with the production
`init`/`getty`/`login` path and a target probe, for both instruction sets:

```sh
timeout 600 cargo xtask qtest --case hdmi-console --arch aarch64
timeout 600 cargo xtask qtest --case hdmi-console --arch x86_64
```

The fixture (`tests/fixtures/hdmi-console/`) is deliberately smaller than the release image: it
uses the production service binaries, getty/login and the rsh login shell, plus a read-only
account fixture. That isolates the console/login path from release-image build time; it does not
disable a service or replace the product getty/login. `getty` resolves the root account to
`/bin/brush`, so the fixture stages the product `raven-rsh` binary at that path; brush itself,
completion and the release profile stay covered by `brush-login` and `login-retry`. The
HDMI-console contract is the console output path, not a second brush test.

What the case proves:

| Claim | Artifact |
|---|---|
| Firmware config leaves mode to EDID preferred timing and keeps 32 bpp/ignore-alpha/hotplug/overscan, from the actual `xtask/src/pi.rs` `CONFIG_TXT` literal | `build/fixtures/hdmi-console/config.txt`, `host.log` |
| `raven-fb` renders the exact native/default 8x16 glyph, scrolls and keeps the visible cursor | target `hdmi-console: blit/scroll ok`; host `build/qtest/hdmi-console.ppm` |
| Mailbox/EDID encode/decode return errors or preferred timing as specified; the kernel's `fb.rs` failure paths stay `UART only` and contain no panic/unwrap | target `hdmi-console: mailbox fallback ok`, `hdmi-console: edid ok`; host `host.log` source checks |
| The styled screen (title, 80-column rules, timed rows, `Welcome`) is on the serial stream the Pi 4 kernel mirrors | target `hdmi-console: styled screen` block in `build/qtest/hdmi-console.log` |
| Boot banner and the real `login:` prompt are on the same stream | `build/qtest/hdmi-console.log`, `hdmi-console.json` |
| Login `root`/`raven`, shell prompt, one command and clean `init exited (0)` | same serial log |

The QEMU `virt` harness has no Pi 4 firmware mailbox and no panel, so there is no hardware
framebuffer capture. The honest chain is: the serial log is the byte stream that
`arch::aarch64::serial::{write_str,write_bytes}` mirrors to `fb::write_text` on a Pi 4 build;
the target probe prints the styled screen and runs the same `raven-fb` blitter and EDID parsing in
the guest; and the host check renders that screen into `build/qtest/hdmi-console.ppm` at the
1280x720x32 fallback geometry. The
`hdmi-console: styled screen` marker separates the probe's lines from the init's concise boot
report; the real getty owns `login:`. The PPM is a synthetic blitter render, not a photo of a
monitor. A real monitor and USB keyboard login remain UI1 board evidence, and no
physical-monitor claim is made here.
