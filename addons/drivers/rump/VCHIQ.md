# Pi 4 VCHIQ integration decisions

## Scope and source

* The release uses firmware analogue output (`dtparam=audio=on`). Remove
  the PWM overlay, DMA-channel probe, pin programming and sibling BSP build
  from the release. Firmware owns GPIO 40 and 41. The independent Setup
  module, OSS, mixer and player continue to use `audiod`.
* Pin NetBSD `36eddebcc36cb0775aa2962005b9c05419a6ff01`. Compile
  `bcm2835_vcaudio.c` and the nine `vchiq` units from `files.vchiq`
  unchanged. Compile with the rump LWP hypercall so user mode never reads
  TPIDR_EL1. The ten BSD-4 headers approved on 2026-12-29 are enumerated in
  `vcaudio-objects.py`. Check dependency hashes, preserve the original
  notices and publish all seven distinct advertising credits on UFS.
* Use the existing dynamic rump host and Raven libc. The bare-metal Rust
  bridge needs fat LTO and one code generation unit to emit PIC for core
  and alloc. Compile the attachment with NetBSD's actual `cfattach`,
  `audio_hw_if`, LWP and mixer layouts. Supply the host DMA map declaration
  to both C environments: the ordinary rump map has inline segments while
  Raven uses a pointer. Retain the NetBSD bus API and sync flags.
* NetBSD's FDT probe names bcm2835. `devd` checks the Pi 4 B identity,
  bcm2711-vchiq, bcm2835-mbox, both translated ranges, SPI 34 level-high
  (INTID 66), and the 1 GiB VideoCore DMA aperture in the live tree. Never
  grant hardware on the archived fallback tree. Follow the NetBSD deferred
  attachment sequence after resource validation.

## Ownership and ordering

* `platd` maps one page and splits it into disjoint doorbell and property
  regions. Only the owner can read DOORBELL0, write zero to DOORBELL2,
  write the channel 3 mailbox word, or acknowledge IRQ 66. The existing
  property mailbox writer serializes the single startup write. No generic
  register, channel, physical-address or `plat:` command is exposed.
* `devd` creates three user events with directional rights. Host slots
  3..7 are the DMA arena, PCM ring, RX (read), TX (signal), INIT (signal).
  The owner gets DMA_INFO read access, IRQ, RX (signal), TX (read), INIT
  (read) after its existing grants. The owner derives the word from the
  kernel's DMA_INFO, checks the entire buffer, and consumes INIT once.
  PCM stays in the client and the NetBSD host.
* EVQ reports IRQ readiness. Consume the pending count, read the latch,
  complete the device access, rearm the GIC and signal RX only for bit 2.
  The host worker calls the original `vchiq_intr` on this notification;
  its bus read returns that latched bit. Coalescing is valid because the ISR
  polls all shared remote events. TX and INIT are asynchronous too.
  No synchronous scheme call runs on the interrupt path.
  At startup multiplex the scheme and INIT. Before the mailbox write,
  launch a dedicated doorbell worker, so ordinary property requests
  and blocking scheme receives cannot delay the IRQ loop.
* The shared slots use Normal-NC. Retain kernel cache maintenance during
  allocation, NetBSD DMA sync and outer-device ordering across notification
  boundaries. Use a separate cached 32 KiB ring for CPU-to-CPU PCM.
* A supervisor-held reference alone would disappear on supervisor death.
  `DMA_FLAG_FIRMWARE_RESIDENT` therefore retains a single charged 512 KiB
  allocation in the kernel, gated by root-device authority, AArch64,
  Normal-NC, 32-bit mask and translated window. Refuse a second grant
  until reboot, even on launch failure. There is no verified firmware
  disconnect handshake. Never reconnect a new transport to the old slots.
* Worker identities are per-thread rump LWPs over `rumpuser_thread_create`.
  This host serves the in-kernel AUDS client only. It has no user bulk page
  registration. The upstream BCM2835 platform disables the suspend timer.
  Networking hosts keep their own synchronization and MMIO paths.

## Audio and acceptance

* Bind AUDS through `audio_attach_mi`. Find the headphone destination by
  querying mixer labels and use NetBSD `set_port`. Raven supplies 48 kHz,
  stereo signed 16-bit little-endian samples. The donor defaults to unity
  gain; master gain and mute remain in `audiod`. Preserve 1,920-byte inline
  messages, 7,680-byte blocks and the donor's two-block prefill. The first
  refill precedes START. Wait for another callback before publishing the
  output scheme. A callback alone cannot establish acoustic output.
* Stage PCM without advancing the read index. Release each range after
  the two-block pipeline reports completion. Fill the next worker block,
  starting with block one. `audiod` targets sixteen periods including
  eight in flight and eight waiting; fill according to consumption to avoid
  cumulative sleep drift. Drain waits for a snapshot of the producer index.
  The host keeps the original PCM grant and attaches a reduced duplicate
  on open. The non-DMA audio tools are also staged on QEMU UFS.
  Count each missing 10 ms period while running. Intentional silence
  during idle and short draining tails do not increment the counter.
  Drain client rings through their last frame, padding only the output.
* Build the null and restart probes as normal dynamic user programs.
  Supply QEMU entropy and explicit console routing as in `audio-tools`.
  The hardware test retains its existing independent WAV oracle.
* `vcaudio-aarch64` runs the host in QEMU without hardware grants. It
  invokes NetBSD core and slot initialization, checking alignment, magic,
  structure size, slot size and master/slave partition boundaries. Its
  timing is a same-process round trip across two threads and two kernel
  events. The QEMU HDA test uses a different codec. Neither exercises the
  Broadcom firmware. Physical acceptance requires the supplied stereo WAV,
  both jack channels, sustained load, mute, volume, persistence and OSS.
  Measure physical latency with a synchronized capture; keep event timing,
  software buffering and end-to-end analogue latency separate.

## Pi startup failure on e0efcf8c5

The board reached VCHIQ state initialization with five host threads.
DTrace recorded four OPEN calls returning ENOENT on an audiod restart.
The installed ELF matched the release binary. Its `vcaudio_attach` called
`device_private` at 0x40a9d4, an unconditional branch to itself. Export
the donor symbol with a direct read of Raven's `dv_private` field; the
inline helper with the same assembler name cannot safely serve as its
implementation. Test across the translation-unit boundary using the donor
declaration before testing slots. The corrected self-test passed on the
Pi and in QEMU. A self-test process has no firmware grants. Replace the
boot image and cold boot to test real attachment; restarting audiod alone
cannot replace a running VCHIQ host or recover its reserved arena.

## Burst handling on 481ed667f

On the Pi, a ten-second silent PCM run paired 1,307 DTrace records with
486 samples of the ring indices. Five gaps of 83–87 ms between worker
transmissions each coincided with four missing periods. Two callbacks
could arrive before the next mixer pump. With only one block waiting,
the second callback had to insert silence. Keep two blocks waiting in
the existing 17-period ring. This adds at most 40 ms of queued audio.
Publish each block with one index update so a callback cannot consume a
partially written block at startup. Allow short drains and small upstream
rings to progress. HDA continues to publish a single period. This change
addresses queue starvation; syscall probes alone cannot locate the cause
of the periodic delay in interrupt delivery.

## HDMI hot-plug monitoring

On the Pi running the 481ed667f kernel with aaadd2100 audiod, the same
10-second WAV produced 10, 0 and 10 worker signal gaps over 60 ms with
HDMI connected, unplugged and reconnected respectively. The longest gaps
were 89.85, 41.07 and 90.87 ms. The queue reported no new missed periods.
The listener reported clean playback while disconnected.

The kernel's fb-monitor reads EDID once per second and previously polled
the mailbox continuously for each reply. After scheduler handover, check
immediately then sleep between bounded retries. Keep early boot polling,
address/channel matching, DMA ownership and hot-plug detection unchanged.
This tests whether CPU contention explains the HDMI-dependent gaps. DTrace
syscall probes cannot distinguish CPU contention from firmware delays.
Retest on the board with HDMI attached and after a hot-plug cycle; check
the displayed mode, worker signal intervals and headphone output together.

## Remote readiness at boot

On 6da5994de, local VCHIQ initialisation at 0.447 s was followed by AUDS
attachment at 0.458 s and `videocore not initialized` at 0.468 s. This
precedes the first periodic EDID check. The donor tests remote readiness
ten times with 500 µs delays. Raven's INIT signal merely wakes platd;
the platform worker still has to publish the slot address asynchronously.
The failed boot did not record whether publication occurred in time.

After signaling INIT once, wait in the host mailbox adapter for the
coherent slot-zero master.initialised flag before connected callbacks.
Check immediately and after at most 2000 one-millisecond sleeps. Keep the
donor check, never republish, and fail closed on timeout. Log the platform
write and the host observation separately. The self-test simulates a late
master and timeout with the slave already ready. Real readiness requires
booting with the hardware grants and receiving a subsequent AUDS completion.
