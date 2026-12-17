<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->

# Pi 4 xHCI/USB host model

`crates/raven-pi4-xhci` is the host-testable model for the Pi 4 USB 3 host function. The
firmware exposes the USB 3 controller as a VL805 xHCI function behind the BCM2711 PCIe bridge; the
controller register layout is the standard xHCI 1.1 map, while the VL805/PCIe BAR, DMA and
interrupt wiring remain board integration work.

## Physical-board bring-up status

The Pi 4 Model B Rev 1.4 has reached HDMI `login:` and enumerated the soldered VL805
(`01:00.0`, `1106:3483`, firmware `0x138a1`). BAR capability reads report xHCI 1.0,
32 slots, five ports and AC64. Image `6e2c0b9e8` verifies command/event DMA, port reset,
Enable Slot and Address Device. Image `a10d4b604` additionally enumerates a VIA hub and its
downstream Apple hub, but stops at its one-tier discovery limit. Image `e19550574` completes
both hub levels, enumerates the keyboard, accepts HDMI login as `raven`, and runs `uname -a`.
**Physical keyboard input and HDMI login are verified on that image.**
The older model-only evidence sections below are not physical-board success claims.

The live firmware DMA window on this board is PCI `0x4_0000_0000` (16 GiB) to CPU zero,
length `0xc0000000` (3 GiB). The inbound BAR2 viewport is rounded to a power of two, while
the kernel retains that narrower allocation limit. Optional `brcm,scb-sizes` controls
memory-controller port sizes independently of the BAR2 encoding.

The latest board run confirms config identity survives the DMA-backed handoff and reports
31 VL805 scratchpads with 32-byte contexts. That requires 159,744 bytes (156 KiB) in the
current layout, exceeding the former 64 KiB grant. `pcid` now supplies 256 KiB on the Pi 4
path only; ACPI retains 64 KiB. Initialization and driver diagnostics use the same required-size
calculation, and tests cover rejection of 64 KiB and all 31 pointers within the larger grant.
Matching No-op command completion and root-device addressing are now board-verified. This
does not prove interrupt delivery: the driver also polls the event ring.

### Keyboard topology correction

The physical log now establishes the upstream topology:

```text
VL805 root port 1
  VIA hub 2109:3431 (high speed, four ports)
    port 3 -> Apple hub 05ac:1005 (high speed)
      port 2 -> Apple keyboard 05ac:021d (low speed, slot 3)
```

The previous one-tier implementation disabled the Apple hub as unsupported instead of exploring
it. The successful image reports route `0x23`, TT `2:2`, HID interface 0, endpoint `0x81` and a
75-byte report descriptor. Interface 1 is non-boot HID and is not bound as the keyboard.

`raven-xhci::keyboard` now provides the same discovery path for Pi 4 and the real QEMU driver:

- Direct boot keyboard or a bounded **USB 2 hub tree**, up to 15 ports per hub and five downstream
  route nibbles. Seven retained hubs plus one probe/keyboard fit the eight-device software limit.
  SuperSpeed hub discovery remains unsupported.
- Read the first eight device bytes and evaluate EP0 MPS before requesting the full descriptor.
- Hub descriptor, port power and power-good delay, debounce, reset/recovery and change-bit
  clearing follow USB 2 chapter 11 and FreeBSD `usb_hub.c` behavior.
- Private output contexts and EP0 rings per addressed slot; additional 4 KiB banks follow the
  complete scratchpad region and are bounds-checked against the existing grant. Disable Slot
  precedes reuse. The Pi grant remains 256 KiB; the ACPI grant remains 64 KiB.
- Root port/route/TT slot and port follow FreeBSD `xhci_configure_device`. Alternate zero keeps
  USB 2 high-speed hubs in single-TT mode. Periodic endpoints include Max ESIT Payload, following
  the BSD endpoint encoder's bandwidth accounting.
- Append each port at the next route nibble; keep the physical root port unchanged. Full/low-speed
  children of a high-speed hub use that hub's slot and port; further full-speed hubs inherit that
  translator instead of substituting their own slot. A nearer high-speed hub supersedes it.
- Bind a boot-keyboard interface (class 3/subclass 1/protocol 1, alternate zero), not arbitrary HID.
  Configure its actual endpoint/DCI and direct HID requests to its actual interface.
- Poll empty hub ports without restarting the controller. Unsupported children are skipped until
  connection changes. A stable unsupported root device is logged once and waits for unplug.
- Explore parents before descendants even after node-index reuse. When a branch detaches or its
  port resets, disable descendants deepest-first, then release their addresses and device banks.
- During service, check the entire bound ancestor chain root-first, never querying an already
  disconnected downstream hub; preserve the outstanding keyboard completion during hub traffic.
  HID setup failures wait for the keyboard attachment to change, not for the permanent VIA root
  hub to be unplugged.

Real x86_64 QEMU covers a direct keyboard, one hub and two hubs. The nested test follows port 3
then port 2, expects route `0x23` and three independent slots, and delivers four injected keys
while checking both ancestor ports. QEMU hubs are full-speed; the physical Pi run separately
verifies low-speed input through the Apple high-speed hub's TT. Dedicated interrupt delivery
and cold/hotplug recovery still need separate hardware evidence.

### Normal boot and debug policy

The normal Pi image starts USB before login through the existing dependency graph:
platform launcher (`plat:` ready) -> PCI firmware/`pci:` -> USB launch -> `usb-boot` -> getty.
Independent services in the existing waves still run in parallel; generic UEFI manifests are
unchanged. The small `usb-boot` helper polls `kbd:status` for up to five seconds after launch.
Ready means HID initialization succeeded and input was queued, never a keypress. An absent
keyboard prints an amber unavailable status and releases login without killing hotplug.
Platform/PCI readiness have their own bounded deadlines.

`kbd:status` is separate from console bytes, accepts complete root-only status updates, and is
cleared on detach/reinitialization. A successful driver logs one identity/topology summary before
publishing readiness. The pre-login check therefore completes before the final rule/banner.

Normal milestones/errors use native retained logging and the kernel's elapsed-time/color renderer.
After handoff they remain logged, not printed over `login:`. Temporary raw UART diagnostics,
per-open duplication, DMA-hint dumps and the first-keystroke trace are removed. Pi PCI and xHCI
detail tracing is off by default (`usb-debug` Cargo feature); disabled traces do not format strings
or perform diagnostic-only register reads. Shared discovery likewise skips descriptor/topology
formatting in the normal Pi path. The QEMU hardware fixtures explicitly request verbose discovery.
`devd test quiet` suppresses resource chatter for the Pi launcher while preserving actionable errors.

Tests cover ready/absent startup, real native `kbd:status` IPC, no-keypress readiness, ordered
assessment/banner/login and suppression of post-handoff routine console output. A clean-image
hardware recheck is required before pushing.

The current correction follows donor behavior, with first-party Rust implementations:

| Area | Behavior reference | Raven change |
|---|---|---|
| DMA cache ownership | FreeBSD `sys/arm64/arm64/pmap.c`, `pmap_page_set_memattr` / cache transition | Clean/invalidate cached allocation zeros before NC ownership; no HHDM data accesses while NC-owned; invalidate before allocator reuse |
| Firmware/PCI enable | FreeBSD `bcm2838_xhci.c`, `bcm_xhci_attach` | Firmware readiness before final BAR/command verification and config snapshot |
| Reset/start | FreeBSD and NetBSD `xhci.c`; Linux `xhci_reset` (behavior only) | Halt; wait for HCRST and CNR; initialize and publish DMA before ERSTBA/run |
| DMA structures | BSD xHCI DCBAA/scratchpad setup | DCBAAP points to DCBAA; returned slot indexes its output-context pointer; capability-sized scratchpads |
| Register/port semantics | BSD split pointer accesses; Linux PORTSC neutralization (behavior only) | Low/high dword pointer writes; never echo PED when powering/reset-acknowledging a port |
| Contexts/events | BSD xHCI context and event handling | CSZ-sized input-control stride; ownership-before-payload ordering; EHB/source acknowledgment before platform IRQ re-arm; restart clears RAM and ring state |

Focused host tests exercise delayed reset, high bus addresses, scratchpad bounds,
DCBAA slot indexing, real PED write-one-to-disable behavior, context strides, DMA publication,
event ownership and restart. These do not simulate non-coherent physical caches.

The real Pi driver checks config snapshot integrity and runs a No-op command before USB
enumeration. `command/event DMA verified` means a matching command completion was read from
the event ring, **not** that IRQ delivery or keyboard input has been proven. Failures report
the stage and a bounded controller/ring state snapshot. Preserve the boot transcript through
cold-plug, hotplug and an actual HDMI login before removing temporary serial diagnostics.

## Model

| Module | Contents |
|---|---|
| `regs` | capability/operational/runtime/doorbell offsets, `USBCMD`/`USBSTS`, `PORTSC`, `Capability`, `PortStatus`, VL805 PCI IDs |
| `trb` | 16-byte TRBs, type/completion codes, Setup/Data/Status/Link/command/event constructors |
| `ring` | command, transfer and event rings with cycle/wrap rules and Link TRBs |
| `port` | port state machine and roothub change bits |
| `seam` | `Host` DMA/IRQ/doorbell hooks and `XhciSeam::submit` for the S61 USB core |

The command and transfer rings reserve the last slot for a Link TRB and flip the producer cycle on
wrap. The event ring is FIFO and reports `Full` rather than overwriting an unconsumed event.

## S61 seam

The `pi4-xhci` driver implements `Host` for the D1 model:

* `allocate_dma` / `free_dma` map the controller-visible DMA buffer;
* `doorbell(slot, target)` writes the xHCI doorbell;
* `wait_event(events, timeout)` inserts the next controller event into the event ring;
* `acknowledge_irq` clears the interrupter.

`XhciSeam::submit(Transfer { slot, endpoint, trbs }, timeout)` queues a Setup/Data/Status sequence,
rings the doorbell, waits for the matching Transfer Event, completes the queued TRBs and returns the
completion code and residual length. The command ring is exposed for Enable Slot, Address Device and
Configure Endpoint commands. The fixture `tests/fixtures/pi4-usb/synthetic-trb.txt` is an
own-construction TRB sequence used by the host test.

## Driver integration

`userland/drivers/pi4-xhci` has two paths:

* `pi4-xhci test` (the `pi4-usb` qtest): runs one D1 ring sequence, enumerates a synthetic boot
  keyboard through S61, binds it to the S62 `KeyboardService`, and decodes the key `a`. The qtest
  initfs contains only `raven-init` and the driver.
* default: maps BAR0, the function configuration page, a DMA buffer and the legacy IRQ through
  `devd`, then drives the standard xHCI controller through `raven-xhci` and the S61/S62 path.

The qtest serial:

```
pi4-xhci: ring trbs=3 completion=success
pi4-xhci: device vendor=0x0627 product=0x0001 class=0 configs=1 interfaces=1
pi4-xhci: hid interface=0 report=63 ep=0x81
pi4-xhci: keyboard boot protocol ok
pi4-xhci: key=a
pi4-xhci: ok
```


## Board steps (UNVERIFIED)

1. Locate the VL805 xHCI function on the BCM2711 PCIe bus and map its BAR.
2. Allocate command/event/transfer rings and the device context array in DMA memory, program
   `CRCR`, `DCBAAP`, `ERSTBA`/`ERSTSZ` and `CONFIG`, then set `USBCMD_RUN`.
3. Route the xHCI interrupt through the Pi 4 GIC and program `IMAN`/`IMOD`/`ERDP`.
4. Connect a USB device, reset the port, read `PORTSC` and run Enable Slot / Address Device /
   Configure Endpoint.
5. Enumerate a HID keyboard through S61 and read its boot reports through S60.

No board run exists; every hardware result above is UNVERIFIED. The model proves only the register,
TRB, ring, port and seam logic on the host.

## Pi 4 release staging (USB1)

The Pi 4 release profile now stages the pieces that were missing:

| Item | Path | Role |
|---|---|---|
| xHCI probe | `/sbin/pi4-xhci` | PCIe VL805 enumeration and S61/S62 boot-keyboard decode |
| keyboard queue | `/sbin/usb-hid`, service `usb-hid` | serves `kbd:` over the bounded `ConsoleInput` queue |
| boot probe | service `usb-xhci` | runs `devd test` once after `pcid` and `usb-hid`; never registers `dev` |
| driver entry | `profiles/pi4-release.d/drivers.conf` | PCI ID `1106:3483`, BAR0, DMA and legacy IRQ |

`usb-xhci` is `required = false` and `restart = "never"`: a missing VL805, keyboard, BAR or IRQ
leaves UART getty/login untouched. `usb-hid` is also optional; with no keyboard its `kbd:` queue is
empty and `READ` returns `EAGAIN`. The platform `devd dtb launch` still owns `dev:` and the GENET/
platd entries; `devd test` does not register `dev`.

## PCIe, VL805 BAR and IRQ

The Pi 4 BCM2711 exposes a PCIe root complex. The USB 3 host function is the VIA VL805
(`vendor 0x1106`, `device 0x3483`, xHCI class `0x0c0330`) on that bus. The board revision may
report a different revision/ID; the value is read from config space, not assumed by the driver.

| Resource | How it is obtained | Handoff |
|---|---|---|
| BAR0 | PCI config BAR0; size comes from `devd` as `bar_size=` | `devd` opens `pci:/<bdf>/bar0` and transfers it; child handle 3 |
| Config space | `pci:/<bdf>/config` page | transferred as child handle 4 |
| DMA | `devd` allocates the requested length and appends `dma=<len>` | child handle 5; `pi4-xhci` checks `MIN_DMA_LEN` |
| IRQ | legacy line from PCI config, `resources=irq` | child handle 6; `pi4-xhci` waits/acks through `IRQ_HANDLE` |
| Doorbells/rings | BAR0 offsets; command/event/transfer rings in DMA | S61 `RealSeam`/`Host` |

`pi4-xhci` also reads the configuration page for the vendor/device IDs before touching BAR0. The
VL805 board BAR size, IRQ routing through the GIC, and the actual `pci:` BDF are **UNVERIFIED**;
UI1 records them. The model and qtest use the D1 synthetic seam, not a hardware claim.

## HID report and console mapping

The S60 decoder consumes the standard 8-byte boot-keyboard report:

| Report byte | Meaning |
|---|---|
| 0 | modifier bitmap (Ctrl, Shift, Alt, GUI) |
| 1 | reserved |
| 2..=7 | up to six HID usages; `0` is empty |

The keyboard service selects the boot protocol, validates the report descriptor and queues ASCII
on a press only (releases never queue). US layout is the first layout; the model also carries the
UK map. The requested set is:

| Input | Console byte |
|---|---|
| printable US key | its ASCII byte |
| Shift + letter | uppercase |
| Enter | `0x0a` |
| Backspace | `0x08` |
| Ctrl-D | `0x04` (EOT) |
| Ctrl/Shift/Alt alone | no byte |

The queue is `usb_hid::ConsoleInput`, 256 bytes, single-reader. `usb-hid` exposes it as `kbd:`:
`READ` drains bytes (empty → `EAGAIN`), `WRITE` appends (full → `ENOSPC`). The xHCI driver pushes
the decoded bytes to `kbd:` best-effort; the fake `pi4-usb` qtest drains its local queue. CON1 will
consume `kbd:` for the HDMI console; UART remains the recovery path.

A non-keyboard HID descriptor is rejected by `KeyboardService::init`; a mouse interface is not
bound to the keyboard service. There is no hotplug/re-enumeration beyond the boot-time probe in
USB1; hotplug remains the S66 follow-up.

## Failure modes

| Failure | Effect | Boot impact |
|---|---|---|
| No VL805/PCIe function | `devd test` reports no matching driver and exits 0 | none; UART getty/login works |
| BAR/config/DMA/IRQ mapping fails | `pi4-xhci` prints the error; `usb-xhci` fails optionally | none; `required = false` |
| No keyboard attached | `usb-hid` serves an empty `kbd:` queue; xHCI probe finds no device | none |
| Non-keyboard HID | descriptor/class rejected cleanly; no bytes queued | none |
| Endpoint stall/reset | driver reports the error and exits; queue unchanged | none |
| `usb-hid` absent/crashed | xHCI push is best-effort and drops the bytes; local transcript remains | none |
| Queue full | `ENOSPC`; newer bytes are not silently overwritten | none |
| UART failure | separate `consd`/`DEBUG_READ` path; USB does not replace it | independent |

The release image still boots with no keyboard. A keyboard is never a boot dependency; only UI1's
interactive HDMI login requires one.

## Board evidence plan (UI1)

1. Boot the Pi 4 release image from SD (SD1) with UART attached; capture the full serial log.
2. Confirm `pcid` sees the VL805 function and `usb-xhci` logs the PCI match/BAR/config/DMA/IRQ
   handoff. If `pcid` cannot reach the PCIe bus, record the exact failure; do not fake a match.
3. Attach a boot-protocol USB keyboard before boot; confirm the `pi4-xhci` device/HID/key lines and
   `usb-hid: kbd queue ready`.
4. On HDMI, type the root password and `uname`; the bytes must appear through `kbd:`. Type
   Enter, Backspace and Ctrl-D and record the console bytes.
5. Repeat with the keyboard unplugged: UART getty/login must still work; HDMI shows the login
   prompt with no keyboard bytes and boot does not wait.
6. Record the board revision, VL805 ID, BAR size, IRQ line, serial/HDMI transcript paths and any
   divergence. Keep the first failure; do not replace it with a synthetic result.

## DR-57 / DR-52 donor reconciliation

Revisions from `ravenbsd-resources/donors.lock`: `netbsd 36eddebcc36cb0775aa2962005b9c05419a6ff01`,
`freebsd 133344405f532bd54ff3629a77d4c4e062f01fdb`, `illumos-gate
586678ac1bcbd77644a6ec4dac7f79d676cfb4ec`, `linux adc218676eef25575469234709c2d87185ca223a`.

| Topic | Illumos finding | BSD file/licence | Linux finding | Decision |
|---|---|---|---|---|
| xHCI controller/rings | `illumos-gate/usr/src/uts/common/io/usb/hcd/xhci/xhci.c` (CDDL-1.0): first BAR, command/event rings, interrupt/event handling; design/quarry only | NetBSD `sys/dev/usb/xhci.c` (BSD-2-Clause) and `xhcireg.h`: command/event/transfer ring and port state machine | `linux/drivers/usb/host/xhci.c` (GPL-2.0) read-only outcome | First-party Rust `raven-xhci`/`raven-pi4-xhci`; no CDDL/GPL copy; the BSD driver is kernel-coupled, so behaviour was read and the userspace model/register constants were independently written |
| Boot keyboard/HID | `illumos-gate/usr/src/uts/common/io/usb/clients/hid/hid.c` (CDDL-1.0): HID parser/client split | NetBSD `sys/dev/usb/ukbd.c` (BSD-2-Clause): boot report, modifier/keycode translation, press/release | Linux `drivers/hid/usbhid` (GPL-2.0) read-only | First-party `raven-usb-hid`/`usb-hid`; the mapping and queue are original Rust; no donor code copied |
| PCI/VL805 handoff | No Pi-specific VL805 path; PCIe/PCI resource model is the idea | NetBSD PCI resource allocator (BSD) and FreeBSD `xhci_pci` (permissive) as behaviour references | Linux `xhci-pci.c` read-only | `pcid` + `devd test` + handle transfer; no code copied |
| Console seam | Doors/STREAMS are the service multiplexing quarry; no keyboard driver in the base | BSD `tty`/`wskbd` input-to-console layering | Linux input subsystem outcome only | Bounded `ConsoleInput` + `kbd:` scheme; CON1 consumes it; no shared-memory/process-server shortcut |
| Tests | N/A | N/A | N/A | Host unit tests and the synthetic `pi4-usb` qtest; board UNVERIFIED |

No `PROVENANCE.toml` import is added: no permissive donor file was transpiled or copied. The
existing first-party crates and the D1/D2 model predate this staging ticket.
