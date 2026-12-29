# USB audio class boundary

Use the native `raven-usb-audio` crate. Keep the existing RP1 model as a
test model; its Normal TRBs and simulated feature responses cannot drive
hardware. Use `raven-usb-core` for composite descriptors and interface
claims, `raven-xhci` for the controller, endpoint admission and DMA, and
the existing audio server for PCM and selection. Class code consumes
packet lengths and opaque completions; it never maps the BAR or DMA.

The alternative inspected was NetBSD `sys/dev/usb/uaudio.c` 1.185.
It has Type I UAC1 and UAC2 formats, mixer entities, input/output
callbacks and multiple channel buffers. The default alternate parser
skips asynchronous OUT and adaptive IN needing a sync pipe. Enabling
`UAUDIO_MULTIPLE_ENDPOINTS` alone does not implement a feedback loop.
`uaudio_get_rates` unions rates per direction, which can associate the
wrong clock with an alternate. Its channel-open path can proceed after
a failed rate change. Require a verified rate for the selected terminal.

Reuse the terminal/source traversal, independent channel state, queued
transfers and residue arithmetic approach from `uaudio_chan_ptransfer`.
No NetBSD source is copied. A hosted port would additionally need
`usbd_*` request, interface, pipe, xfer, callback, abort and detach
semantics across the controller boundary and still need new feedback
and clock logic. The native path keeps one DMA owner and avoids another
per-packet process crossing. Latency and CPU still require measurement.
The tradeoff is maintaining the class parser and clock logic ourselves.
VCHIQ and the NetBSD analogue driver remain separate.

`tests/data/m0.usb` contains device and configuration descriptors only;
`m0.hid` is the HID report descriptor. No string descriptors or report
traffic are embedded. Linux negotiated high speed. Report 1 declares
consumer controls, report 2 telephony, 3–6 LED outputs and 7–8 vendor
reports. Physical button mappings require correlated input events.
Linux exposes speaker volume and mute but only capture mute. A feature
bitmap alone is insufficient to establish a working volume range.
