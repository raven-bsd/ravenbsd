# USB audio implementation and verification

The automated checks below cover separate parts of the path. Physical
acceptance is open. See [the class boundary decision](ARCHITECTURE.md).

| Area | Implemented and exercised | Remaining work |
|---|---|---|
| USB-01 | Composite claims, hub scan, parent-first status, child-first disable, direct and hub keyboard QEMU tests | Exercise repeated physical changes, multiple roots and more than one live keyboard |
| USB-02 | USB 2 single-transaction Isoch IN/OUT TDs, xHC periodic admission, independent DMA banks, short IN completions | High-speed hardware, bandwidth exhaustion under load and high-bandwidth endpoints |
| USB-03 | Stop/drop and Disable Slot fences; tests for bank reuse and a pending event at cancellation | Timeouts, hot-unplug and memory reclamation on hardware |
| USB-04 | Native UAC1 collection and UAC2 IAD discovery, relocated interface, entity and endpoint tests | Additional terminal graphs, selectors, multipliers and physical UAC2 clocks |
| USB-05 | Exact Type I capability matching, including mono packed and stereo padded 24-bit | The mixer output path currently selects only compatible 48 kHz stereo S16LE. Other formats require PCM conversion or a native precision path |
| USB-06 | Fractional scheduling, explicit feedback, implicit IN source association and measurement | Physical feedback, missing-feedback recovery and sharing a feedback source with a capture client |
| USB-07 | `usbpcm:out0` shared mixer ring and location-based Pi preference with analogue fallback | Publish multiple concurrent USB outputs and use serial identity when available |
| USB-08 | Master Feature Unit probing, readback and software fallback. Software microphone attenuation and mute | Physical gain, mute and per-channel hardware coverage |
| USB-09 | Named output list, per-device settings, compensation test, physical reboot persistence and HID volume updates | Input selection, capabilities, counters and live device list refresh |
| USB-10 | `audio:in0` on-demand S16LE reads, `audio:mic` control/status, short frame and overrun tests | Capture waveform, latency and isolation on hardware; independent preferred input |
| USB-11 | Separate capture and playback queues with independent formats and a shared-clock guard | Physical simultaneous streams, removal and drift |
| USB-12 | Host tests and QEMU WAV, HID and HDA checks | Physical DTrace, 30-minute playback under CPU, network and filesystem load, analogue regression and measured reclamation |

## Reproduction

```sh
cargo test --locked -p audiod -p pi4-xhci -p raven-module-sound -p raven-proto-audio \
    -p raven-usb-audio -p raven-usb-core -p raven-xhci -p xhci
cargo build --locked --release --target aarch64-unknown-none -p pi4-xhci -p audiod
cargo build --locked -p xtask
for case in usb-audio usb-pcm usb-audio-hub usb-keyboard usb-keyboard-hub hw-sound; do
    target/debug/xtask qtest --case "$case" --arch x86_64 || exit 1
done
```

`usb-audio` submits a diagnostic tone. `usb-pcm` runs the hardware sound
client through `audiod` with both WRITE and SET_BUFFER. `usb-audio-hub`
places a keyboard before the audio device on a USB hub, injects four key
presses while PCM is queued and checks the waveform. The WAV oracle
measures QEMU's audio backend. No QEMU result establishes physical sound.

## Current capture interface

Opening `audio:in0` requests exclusive recording. Reads return whole
interleaved S16LE frames or EAGAIN. Closing the reader stops capture.
`audio:mic` reads 23 bytes: software gain percentage, mute flag, little
endian u64 location identity, little endian u32 rate in Hz, channel count
and little endian u64 dropped frames. Write two bytes for gain and mute.
The first compatible input currently supplies this interface.

## Physical checks

On Pi 4 image `a0a6051c5` with live updates to `audiod`, `raven` and
the Sound module, Setup selected USB before Apply. The EMEET M0 played
the Right Channel recording clearly according to the listener. At 48 kHz
stereo S16LE, the completed frame counter advanced from 917760 to 1397760
and cumulative underruns stayed at 126. Disconnecting the Setup terminal
restored analogue. This covers one recording only.

An earlier run switched to analogue twice and accumulated 126 underruns.
DTrace showed two threads receiving requests in the controller process;
playback status returned alternating microphone and speaker identities.
The live mixer rejects microphone records. The single `usbpcm` dispatcher
shipped in the next test image. Physical capture checks remain open.

With the device profile update deployed over SSH on the same image, the
Setup list restored 98% right on analogue and 96% right on USB across
switches. Set default and Apply saved USB. Restarting `audiod` restored
USB at 96%. The original unsaved analogue default was restored afterward.

On `b1cb5e1ec`, Setup displayed `eMeet M0` and the listener confirmed
immediate volume button response and synchronized controls. The kernel
log recorded Consumer Control events. After Apply and a physical reboot,
USB was selected with the saved 95% level (analogue 85%).

The original startup clip suffered 107 underruns on one boot and 123 on
another. The latter reached getty at 9.717 s, before the sound service
started at 12.678 s. The cause of the earlier boot delay is unresolved.
With the `cf5c79cd6` player, mixer and WAV installed on `b1cb5e1ec`, a
clean halt and physical restart reached getty at 2.700 s. USB selection
occurred at 4.021 s and startup-sound launched at 4.081 s. The listener
confirmed clean playback; 408000 frames completed at 18.262 s with zero
underruns and the player exited successfully. The 8.5 s stereo S16LE
clip measures -12.00 LUFS integrated and -1.70 dBTP at 48 kHz.

On `0c6e2aa21` with live Setup and mixer updates, the listener and an
independent SSH terminal saw the list change to disconnected and back to
the product name without keyboard input. The log shows USB removal at
619.095 s, analogue selection at 619.158 s, USB rediscovery at 623.345 s
and USB selection at 623.432 s. The old boot driver lost keyboard input
on this reconnect. Replugging the keyboard restored input but also
reopened USB audio. Repeat both directions with the new controller,
checking port status, keyboard input and audio continuity independently.

On `c83778996` the listener repeated EMEET removal and reconnect with
no keyboard light restart or loss of input. The Pi log shows the audio
leaf removed twice (296.952 and 309.810 s) and rediscovered at 300.945
and 315.868 s, with no keyboard rebind between those events.

During concurrent tracing, playback and SSH the console temporarily
stalled. `dmesg` reported repeated CPU 1 TLB shootdown acknowledgement
delays and releases. After recovery and disabling probes, a ten-second
test with slider changes advanced USB from 6212640 to 6692640 frames
with cumulative underruns unchanged at 133. The stall requires separate
investigation; the short playback check does not establish load stability.

Record DTrace scheduling and transfer completion timing alongside queue
occupancy, missed intervals, short packets, hardware and software gain,
underruns, overruns and CPU use. Compare device and host elapsed frames
for each direction. Verify left, right and both channels, pitch, switching,
reconnect and keyboard use. Repeat removal during playback, capture and
duplex. Compare resource counts before attachment and after each disable
fence. Test asynchronous output and UAC2 separately from synchronous UAC1.
