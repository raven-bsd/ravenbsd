<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->

# Pi 4 HDMI text console (HDMI1)

Status: **the previous board images failed display acceptance (tiny text, clipped edges,
damaged cursor and flicker). Host/QEMU results do not override those failures.** This is a firmware linear display buffer
rendered as a text console. It is not GPU/DRM, has no acceleration and makes no claim about a
monitor result.

## Current display correction

The current path differs from the original HDMI1 design described below:

* **Display mode follows the negotiated VideoCore mode.** `fb.rs` queries `GET_PHYSICAL_W_H` and
  `GET_OVERSCAN`, clears a nonzero overscan border with `SET_OVERSCAN` and verifies it, then
  recovers the full raster by adding the original border back only when the border was cleared.
  It requests the framebuffer at that negotiated geometry with physical = virtual size, zero
  virtual offsets, 32 bpp, ignored alpha, RGB requested first and BGR honored if the firmware
  returns it. The response is validated for physical/virtual size, offsets, depth, order and
  pitch (`pitch >= width * bytes_per_pixel`) before mapping; the renderer uses the returned
  pitch and stride. On a single HDMI output the kernel separately queries the firmware's
  `GET_DISPLAY_TIMING` (0x40017). With zero overscan, that raster takes precedence.
* **Automatic selection.** `raven_fb::display` validates the EDID 1.x base block and
  optional first CTA extension. It ranks supported progressive separate-sync detailed
  timings: preferred base descriptor, native CTA descriptors, then other descriptors
  in order. It derives sync edges, totals and refresh from the advertised pixel clock.
  It does not synthesize timings from resolution codes. A backend implements
  `DisplayDriver::supports` and `program`; `Capabilities` checks clock range, raster
  bounds and horizontal granularity.
* **Pi 4 programming.** A single identified HDMI output needs even horizontal timings.
  The backend uses the firmware port clock limit or a conservative 165 MHz limit when
  absent. It keeps matching timing, otherwise requests `SET_TIMING` (0x48017). When
  `GET_DISPLAY_TIMING` works, it verifies the result before and after framebuffer
  allocation and attempts rollback on failure. As in Raspberry Pi Linux
  `vc4_fkms_get_fw_mode`, a zero pixel clock means no mode was returned, even if
  firmware filled in other fields. A malformed nonzero timing stops the switch.
  The kernel retries missing readback after allocation. A SET acknowledgement or
  a successful SET property list followed by a zero-clock reply for that port
  permits trying the matching framebuffer but leaves `native=false`. If the
  provisional allocation fails, the kernel retries the firmware geometry. A signal
  without readback cannot be confirmed or restored by the driver.
* **Display changes.** The Pi monitor worker samples firmware EDID once per second.
  Two consecutive identical samples confirm a change. It waits for any in-flight
  scanout write to finish, detaches the old console, and applies the same policy on
  reconnect. A replacement framebuffer must lie inside the mapped VideoCore region.
  Reattaching starts a fresh console; existing PTYs retain their session size. UART
  remains available. Detection depends on firmware supplying updated EDID.
* **Boot diagnostics expose the actual pipeline.** `fb: HDMI` records identify the
  display count, port ID, timing queries, clock limits and timing writes as attempted.
  `status` and `response` are the hexadecimal mailbox and tag status words; `data`
  shows the first two payload words in decimal (display/VIC and kHz for a timing).
  An unanswered tag can still contain the original request. The kernel logs the firmware/EDID modes,
  overscan transition/final values, final requested/returned mode, mode source (`firmware`
  or `edid`), physical/virtual geometry, virtual offsets, allocation size, pitch,
  row bytes, `pitch_exact`, RGB/BGR order, `native`, the EDID-preference mismatch (if any), and
  the selected console grid/font/origin. UART mirroring remains unconditional.
* **Full-cell layout.** `raven_fb::present::ConsoleLayout` selects a native Terminus strike,
  divides the framebuffer dimensions by the cell dimensions and centers the complete cells.
  At 1024x600 on a 10.1-inch panel, 10x20 glyphs fill 102x30 cells
  (1020x600 pixels at origin 2,0).
  Every glyph bitmap pixel maps directly to one
  framebuffer pixel: no anti-aliasing, blending, bilinear/bicubic resampling, synthetic
  stretching or fractional placement is used. Optional explicit inset layouts remain available
  (`x`/`y`), and the generic pixel presenter still supports explicit integer replication for
  callers that request it. The boot formatter uses the selected column count and `getty`
  reads the kernel's `FB_CONSOLE_SIZE` snapshot for each new PTY. The bounded native cell grid covers
  up to 3840x2160 and 32,768 cells per screen.
* **Readability.** Automatic selection evaluates all native strikes, preserving 80x25
  where possible. It aims for a cell height of at least 4 mm when EDID dimensions
  are credible, then minimizes distance from 100–120 columns and 30–40 rows.
  Ties favor the larger strike. Conflicting sizes, implausible density or mismatched
  aspect ratios disable the physical-size adjustment.
* **Administrator preference.** Append `console_font=large` or `console_font=10x20`
  to the existing line in `cmdline.txt`. `auto` is the default. `normal` uses only
  the grid targets; `compact` and `large` step one native size down or up from normal.
  Explicit sizes (`6x12`, `8x16`, `10x20`, `12x24`, `16x32`) may go below 80x25.
  Unknown sizes or strikes that cannot fit the framebuffer or cell storage fall back
  to automatic selection. The preference persists across display changes.
* **Bounded scanline staging eliminates direct scanout rasterisation.** Logical terminal cells
  are authoritative. The console retains primary and alternate cell grids, tracks dirty cells
  selectively, and uses bounded static early cell storage before the heap exists. The deferred
  worker snapshots only the bounded dirty-cell change set and compares it with a compact
  last-presented logical cell grid to discard unchanged cells or cursor-only no-ops. Changed
  cells are rasterised into one bounded text-row scratch band (at most 3840x2160-layout 32-pixel
  cells at 32 bpp, 491,520 bytes of static scratch) and then committed as complete horizontal
  scanline runs in top-to-bottom order. Each changed run is cache-cleaned after its committed
  scanline, with one barrier per completed presentation. Scanout never receives partially
  painted cells, intermediate background clears, in-place cursor XOR read/modify/write passes,
  or unchanged cells; an idle worker sleeps without rewriting the framebuffer. There is no
  `SHADOW`, pixel `snapshot`, pixel `previous`, or `primary_pixels` full-screen software buffer.
  Synchronized output still exposes only the completed image; this is **not** a vsync/page-flip
  guarantee. A 64-KiB update limit prevents an unterminated writer from holding presentation
  forever.
* The font interface is font-agnostic (`ConsoleFont`/`BitmapFont`, chosen per layout and passed
  into `TextConsole::with_font`); regular and bold faces are selected by SGR bold. The renderer
  uses native Terminus pixels for Latin extended, Greek, Cyrillic, box drawing, block elements,
  braille, arrows and Powerline code points. Small procedural fallbacks fill the upstream gaps:
  box dashes U+2504..U+2507 and U+254C..U+254F aligned to native box strokes, upper/right
  one-eighth blocks U+2594/U+2595, UI icons U+25A3/U+25B8/U+25BE/U+2610..U+2612/U+2699, and
  fallback Powerline shapes if a future font lacks them. Every unsupported code point uses the
  same `?` replacement glyph; box/block joins were verified across adjacent and mixed cells.
  NetBSD VT100 semantics retain CSI counts, delayed wrapping, non-erasing backspace,
  save/restore, erase ranges and a reversible cell-inversion cursor. Brush and `rtop` bracket VT
  redraws with DEC synchronized output (`CSI ?2026 h/l`); the parser retains this state and
  partial UTF-8 across arbitrary writes. The alternate screen swaps logical grids rather than
  copying pixels.
* The mailbox property buffer owns complete 64-byte cache lines; invalidating a response must
  not discard dirty neighboring kernel state.

Regression checks include native pixel-exact glyph rows, intact remainder/pitch padding/last
cell, centered remainders, full-cell 1:1 selection, golden pixel agreement with the previous
renderer at identical geometry, dirty-cell snapshots and scrolling/cursor/alternate-screen
restoration, the real boot timestamp formatter and complete greeting, and no intermediate
erased frame for 1-, 7-, 256- and 4096-byte transport splits. Presentation-behaviour tests also
verify complete monotonic scanline commits, untouched future scanlines before commit, static
output presented once with no idle rewrites, continuous scrolling that never repaints unchanged
trailing cells, whole-cell cursor recomposition/restoration, synchronized rtop-style redraws
that clean only changed cells, alternate-screen restore and unused borders, and the bounded
scratch budget across normal native layouts. Mailbox tests cover overscan encode/decode and
malformed replies, full-raster recovery, RGB/BGR order and pixel bytes, and display-response
virtual/offset validation. Font tests cover BDF conversion, lookup, regular/bold selection,
complete box/block/braille coverage, procedural fallbacks and pixel joins between
adjacent/mixed box cells. Brush's actual renderer is replayed through `raven-fb` and compared
pixel-by-pixel and cursor-by-cursor against its VT100 reference, including typing, movement,
deletion, history-shaped replacement, completion and multi-row input. Raven Setup's footer is
replayed through Crossterm and `raven-fb` to verify all Unicode hints use supported glyphs and
that incremental footer redraws leave no stale cells (the old 8x16 table rendered missing
`↑ ↓ •` and gear hints as `?`; the footer renderer also explicitly clears reused footer rows).

The host checker emits synthetic 720p, 1080p and UHD PPMs.
The preview generator (`tests/fixtures/fb-previews`) emits lossless unscaled PNGs and exact
integer nearest-neighbour 3x crops of actual boot/login, Raven Setup, rtop and Unicode coverage
frames at 1920x1080, 1024x600 and 1280x720 under `docs/previews/fb-console/`, with the grid
centered in the framebuffer. These are host-rendered software previews, not
monitor captures. Physical readability, HDMI/display scaling, cropping and UART integrity still
require board acceptance. Keep previous images and failed-board reports as evidence.

**Sections below record the original HDMI1 implementation and donor research; where they
describe fixed 8x16 physical cells, EDID-query display selection, a direct blitter or a
caret cursor, the current behavior above supersedes them.**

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

The image leaves mode selection to firmware and the shared EDID policy. No monitor
configuration file is required. `hdmi_force_hotplug=1` keeps the HDMI pipeline enabled when no monitor is sensed at
power-on. The existing `enable_uart=1`, `uart_2ndstage=1`,
`dtoverlay=disable-bt`, `init_uart_clock=48000000` and `core_freq=250` lines are unchanged: UART
remains the primary boot and recovery console. `hdmi_safe=1` is deliberately not used because it
forces 640x480.

## 3. Mailbox property flow

The ARM core writes a 16-byte-aligned property buffer physical address to mailbox channel 8 and
reads the same address from the channel-8 FIFO. The Pi 4 mailbox frame is at physical
`0xFE00_B880`. Boot uses the HHDM device window and runtime probes use a device
MMIO mapping. `raven-pi4` checks write status at `0x38` and read status at `0x18`.
The monitor worker and `platd` peek at `0x10` before popping `0x00` so each receives
only the reply for its own DMA address on channel 8.

Message layout (`crates/raven-fb/src/mailbox.rs`):

```
header   size (bytes), code (0)
tag      tag id, value-buffer bytes, request bytes, values/padding
...
end      0
```

The kernel first queries the firmware's configured display geometry (`GET_PHYSICAL_W_H`) and
overscan border (`GET_OVERSCAN`). A nonzero border is cleared with `SET_OVERSCAN` (the applied
values are verified by a fresh query when available), and the original border is added back to
recover the full raster for the new allocation. It also requests EDID block 0 (160-byte message,
136-byte payload: block number, firmware status and the 128-byte EDID base block) and validates
its signature, checksum and detailed timings. Firmware geometry is the fallback
when no usable timing is available. If neither source is available, UART remains active.

| Tag | Id | Request | Response |
|---|---|---|---|
| `GET_PHYSICAL_W_H` | `0x00040003` | none | inner display width, height |
| `GET_OVERSCAN` | `0x0004000a` | none | top, bottom, left, right |
| `SET_OVERSCAN` | `0x0004800a` | zeroed border on request | applied top, bottom, left, right |
| `GET_EDID_BLOCK` | `0x00030020` | block number 0, 136-byte payload | block/status plus 128 EDID bytes |

It then reuses the same property buffer for the display allocation message with this fixed order:

| Tag | Id | Request | Response |
|---|---|---|---|
| `SET_PHYSICAL_W_H` | `0x00048003` | width, height | width, height |
| `SET_VIRTUAL_W_H` | `0x00048004` | width, height | width, height |
| `SET_VIRTUAL_OFFSET` | `0x00048009` | `0, 0` | `0, 0` |
| `SET_DEPTH` | `0x00048005` | 32 | 32 |
| `SET_ALPHA_MODE` | `0x00048007` | `2` (ignored) | `2` |
| `SET_PIXEL_ORDER` | `0x00048006` | `1` (RGB) | `1` (RGB) or `0` (BGR) |
| `ALLOCATE_BUFFER` | `0x00040001` | 4096 alignment | bus base, size |
| `GET_PITCH` | `0x00040008` | none | bytes per row |

The firmware clears the header code to `0x8000_0000` and sets bit 31 of each tag's value length.
A tag without bit 31 is a rejected tag; a malformed/duplicate/missing tag is rejected as a whole.
`ALLOCATE_BUFFER` is the allocation form used here; it is the same property that older
documentation calls `GET_FRAMEBUFFER`. The decoder validates that physical and virtual sizes
match, offsets are zero, alpha is ignored, and `pitch * height` fits the returned allocation;
the kernel also requires `pitch >= width * bytes_per_pixel`. BGR responses are rendered with
the matching byte order. The successful `fb:` logs include `mode=firmware` or `mode=edid`,
plus the full mode/overscan/pitch/order/native diagnostics described above.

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
5. Compose changed cells in the bounded scratch band, copy each complete scanline run to
   scanout, clean that run (`dc cvac` over a 64-byte-line span) and execute one `dsb sy` after
   the completed presentation. The console reports only changed scanline runs, so the kernel
   does not clean or rewrite unchanged cells or the whole framebuffer for every log line.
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
| EDID missing, malformed or without supported detailed timing | Keep firmware timing at boot. Without usable geometry, retain UART only. |
| Unsupported depth | `fb: depth <n> unsupported`, no panic |
| Buffer outside the HHDM RAM window | `fb: display buffer outside the mapped RAM window`, no panic |
| Allocation smaller than pitch × height | `fb: response rejected: AllocationTooSmall`, no panic |
| Any later console error | the line was already written to UART; the HDMI write is dropped |

The kernel log writer writes the UART first, then mirrors. A monitor is therefore an extra output,
never a boot dependency.

## 6. Host evidence

`cargo nextest run -p raven-fb` (96 tests at the time of this correction; the mailbox, pixel,
layout and presentation rows below list the current coverage):

| Area | Assertions |
|---|---|
| mailbox encode | exact 120-byte display sequence, tag ids, lengths, terminator; 160-byte EDID request with 136-byte payload |
| mailbox decode | successful response (including BGR), firmware error, missing response bit, missing tag, short allocation; virtual-size/offset validation; overscan encode/decode and malformed replies; full-raster overscan recovery; EDID preferred timing, descriptor skip, high-nibble dimensions, bad checksum/status/no timing |
| request validation | short buffer, unsupported depth, malformed overscan and virtual geometry |
| pixels | depth→format, bytes per pixel, black/white per depth, xterm 256-colour expansion, truecolour channels |
| font | all printable ASCII cells, known glyph, `?` replacement |
| text | clear, glyph, newline, scroll, wrap, backspace, extended SGR foreground/background pixel values, visible caret/underline cursor movement, 16/8-bit white, short screen |
| presentation | complete monotonic scanline commits, untouched future scanlines, no unchanged-cell/idle rewrites, continuous scroll, cursor whole-cell recompose/restore, synchronized rtop-style redraw, alternate-screen restore, unused borders, bounded scratch budget |

The Pi 4 kernel (`RAVEN_PI4=1 cargo check -p raven-kernel --target
aarch64-unknown-none-softfloat`) compiles the shared crate sources through `#[path]`, so the kernel
has no new Cargo dependency and the host tests exercise the same files.

## 7. Board steps for UI1 (UNVERIFIED)

1. Build `cargo xtask image --arch aarch64 --platform pi4 --profile pi4-release` and flash the
   image. Keep the UART connected.
2. Boot with an HDMI monitor attached and capture the UART transcript. Expect the usual
   `RavenBSD kernel`, `platform:`, `mem:` and login lines on UART.
3. Expect the same kernel lines on the monitor after a short firmware hand-off. Capture the UART
   `fb: modes`, `fb: <width>x<height>x32 ... mode=...`, `fb: display physical=... virtual=...
   ... order=... native=...`, `fb: display source=... pitch_exact=... ... edid=... overscan=...`
   and `fb: console ... cells=... origin=...` lines. On a 1024x600 panel that the firmware
   negotiates at its native EDID mode, expect `firmware=1024x600`, `edid=1024x600`,
   `native=true`, `pitch_exact=true`, zero overscan and, on the 10.1-inch panel
   with automatic sizing, a `102x30` cell grid at origin `2,0`.
   If `native=false` or a `fb: display mode ... differs from EDID preferred ...` line appears,
   record the firmware-negotiated mode, EDID preference and overscan values: the mailbox cannot
   change HDMI timing, and the firmware/config.txt mode selection needs board-specific
   conditioning without hardcoding it for other monitors. Capture the monitor with a photo/video
   and record the panel model, native resolution and cable. On a native-mode panel the 1-bit
   native Terminus glyphs should be pixel-sharp, `dtrace --help`/shell colours should match UART
   (including RGB/BGR order), and the login prompt should show the full-height cursor caret
   without flicker or edge clipping. Also scroll continuously and exercise cursor movement, a
   synchronized `rtop` redraw and alternate-screen entry/leave while watching for partial-cell
   flicker or stale cells.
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
| Display buffer allocation | No firmware display buffer | FreeBSD `bcm2835_fb.c` `bcm2835_mbox_fb_init` (BSD-2-Clause) | `simpledrm`/`simpledrmfb` outcome only | One-message request with physical/virtual/offset/depth/alpha/order tags plus `ALLOCATE_BUFFER` + `GET_PITCH`; geometry follows the firmware-negotiated mode after overscan recovery |
| Bus address translation | No VideoCore bus | FreeBSD `bcm2835_vcbus.c/h` (BSD-2-Clause) | `linux-rpi` legacy master view, read-only | `vcbus - 0xC0000000` for BCM2838 SDRAM, validated against the HHDM window |
| Text console/blitter | Illumos `wscons`-equivalent terminal is not applicable | NetBSD `bcm2835_genfb.c` (BSD-2-Clause) attaches `genfb`; the 8x16 glyph data is NetBSD `wsfont/bold8x16.h` (public-domain data, BSD-2 file) | fbcon outcome only | First-party blitter/scroll/cursor; glyph table reused from the already-proven E1d font with the same donor notice |
| Cache ownership | No firmware DMA display buffer | FreeBSD `pmap_mapdev` maps the buffer uncached (BSD-2-Clause) | DMA coherent mapping outcome | CPU HHDM mapping is cacheable, so explicit `dc cvac`/`dc ivac` + `dsb sy` around mailbox and scanout |
| `consd` sink | SMF/console fan-out outcome | CON1 first-party `ConsoleOutput` in `userland/servers/consd` | systemd-logind/seat outcome only | FB1 kernel `DEBUG_WRITE` mirror is the primary login path; the `fb:console` sink stays optional for a userspace provider |

## 9. Open inputs

* The live init presentation of the styled screen is K374. The K386 qtest asserts the styled
  screen through the target probe's serial mirror (marked `hdmi-console: styled screen`) and the
  host PPM; the live init's concise boot report remains in the same transcript and is not an
  HDMI-console gap.
* Real-panel native-mode/EDID evidence: compare the selected timing with firmware readback
  and panel behavior, including disconnect and reconnect.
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
1280x720x32 fixture geometry. The
`hdmi-console: styled screen` marker separates the probe's lines from the init's concise boot
report; the real getty owns `login:`. The PPM is a synthetic blitter render, not a photo of a
monitor. A real monitor and USB keyboard login remain UI1 board evidence, and no
physical-monitor claim is made here.
