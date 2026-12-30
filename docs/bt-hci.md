# RavenBSD private HCI transport v1

The host engine runs in a separate process. Use the Raven scheme client
(`raven_scheme::Client`) and the native service manifest:

```toml
name = "bthost"
namespace_exact = ["plat"]
```

Only the designated service receives this direct grant. Launch the engine
itself, not a wrapper which forks it. No engine is enabled by default.
Inherited namespace visibility, a prefix or UID 0 alone is insufficient.
Do not pass, duplicate or inherit the open handle. There is one owner per
controller. Do not start a second Bluetooth stack in a diagnostics process.

The Pi release ships a **disabled** `bthost` transport check. With the
controller ready and idle, `svcctl start bthost` launches a separate
process (the `hci-check` entry point of the same executable, without
device grants). It claims twice, first closing explicitly, then exiting
with the handle still open. Check `dmesg` and `raven bluetooth status`
after both firmware reloads. Replace that manifest with the engine's unit;
do not enable both. See `userland/servers/platd/src/hci_check.rs` for
an executable example of the client ABI.

`svcctl start` polls for about two seconds. The check waits through an
entire firmware installation, so the CLI can report a timeout while the
probe is still running. Do not start it again during recovery. Confirm
two successful command checks and two retirements in `dmesg`, `stopped 0`
in `svcctl status bthost`, then `ready` in `raven bluetooth status` after
the second reload (about 24 seconds total on the tested Pi).

## Open and packet I/O

1. `open_flags("plat:hci/0", OpenFlags::READ_WRITE)` claims controller 0.
   The path is the v1 binding on this platform. `platd` uses its existing
   dispatcher: Raven RECV is process-wide. A separate `bthci:` dispatcher
   in this process would race platform requests. The engine receives no
   UART, GPIO, IRQ, DMA, firmware or reset-line handles.
2. Subscribe before draining: `raven_rt::input::InputWait::subscribe(fd)`
   or `CALL "input-event-v1"` with an eight-byte reply (little-endian
   event handle and READ rights, both u32). Register for `SIGNALED`.
   Notifications coalesce. Drain reads and retry blocked writes before
   waiting; also wake on a bounded timer for server death and host deadlines.
3. Use ordinary `write(fd, 0, packet)` and `read(fd, 0, buffer)`.
   One operation transfers exactly one packet including a one-byte H4
   discriminator. No stream fragments, padding, native structs or batching.
   Offsets are ignored. All multi-byte fields are little-endian.

| Direction | Indicator | Body |
|---|---|---|
| host to controller | 01 | opcode u16, length u8, parameters |
| controller to host | 04 | event u8, length u8, parameters |
| both | 02 | handle and flags u16, length u16, payload |

Maximum totals: command 259, event 258, ACL 65540. Respect the controller's
smaller advertised TX limits and host buffer configuration. Allocate the
receive buffer once. SCO and ISO are reserved. Vendor commands are
platform-owned. Use a single ordered writer and a single receive consumer.

## Credits and state

Firmware, baud, flow control and IRQ handling belong to `platd`. On claim,
the open reserves exclusive access. It can race the last standalone IRQ.
The worker drains the UART FIFO under standalone accounting, even before
IRQ delivery, and waits up to two seconds for a complete frame boundary
and a positive controller allowance. The final empty FIFO status read
under the channel lock marks the transfer; input arriving after that point
belongs to the host. Opcode-zero credit updates are not replies.
Until handoff Reset returns `EAGAIN`; subscribe, retry on notification,
and reopen after `EPIPE` if the deadline expires. No credit is spent on
`EAGAIN`. At handoff there are no outstanding platform commands or ACL
packets. Use exactly one of the granted command credits for the first
write, with zero ACL credits. The first write must be HCI Reset
(`01 03 0c 00`); await its successful Command Complete before proceeding.
The host reads capabilities, sets event masks and initializes its own pools.
**The external host alone accounts for all command and ACL credits.**
Use Num_HCI_Command_Packets from Command Complete/Status, Read Buffer Size
and LE buffer-size commands, sharing the classic pool when required.
Account for Number Of Completed Packets by handle and reclaim outstanding
credits on disconnect. The transport forwards events unchanged; it never
spends host credits, synthesizes completions or runs discovery during a lease.
Host-side HCI operations, security, connections and profiles belong to the
engine. Transport acceptance only enqueues the packet. Debit credits once
on successful write, never on a failed submission.

## Errors and restart

* `EACCES`: missing direct grant. `EBUSY`: another owner, initialization,
  discovery or recovery. `ENODEV`: offline. Back off between open attempts.
* `EINVAL`: malformed packet or open flags. `EOPNOTSUPP`: unsupported type
  or vendor command. `EPROTO`: reset required. `EMSGSIZE`: short read
  buffer; the packet remains queued. `EAGAIN`: pending handoff, empty RX or full TX; retry
  after notification. Eight TX slots and sixteen RX slots are independent
  of credits. There are no partial writes.
* Close on timeout, hardware error, uncertain delivery or transport failure.
  Last close (including process exit) cancels queued traffic. RX overflow,
  UART failure or a stalled transmission retires the lease and wakes the
  reader. Stale handles fail with `EPIPE`; close and reopen. A fresh open
  uses a new cookie. Never replay a packet or carry credits across opens.
  The platform retires the handle and deasserts only BT_ON, checking
  readback before consulting the retry budget or reading firmware again.
  BT_ON stays inactive during verification. A failed shutdown is logged
  and leaves the endpoint offline; physical power state is then uncertain.
  Only after successful verification does the worker enable BT_ON, check
  ROM identity, reload and restore speed before another claim. Allow time
  for firmware loading (about 11 s on the tested board).
* `raven bluetooth status`, `stats` and `devices` show the last standalone
  snapshot with an ownership marker. Scan, cancel, reset, baud and benchmark
  requests are refused during the lease. No host traffic enters that cache.
