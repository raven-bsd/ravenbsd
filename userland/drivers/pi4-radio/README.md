<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->

# Hosted Pi radio services

The WLAN service uses a private supplicant and an Ethernet ring for `netd`.
See [the WPA add-on](../../../addons/wpa/README.md) for the station
configuration and simulated AP.
WLAN profiles and Classic keyboard bonds share `storage::Sealed`, the
UFS publication code and the single-use pipe reader. Each uses its own
wrapping key, authenticated context, filename and fixed record length.

## SDPCM transmit credits

The controller advertises one sequence window for EAPOL and ordinary TX.
`Wlan::receive` applies validated header-only updates before BCDC dispatch.
On `NoCredit` the reply or ring descriptor stays queued. Resume when the
controller advertises space. The simulated AP returns its slot on acceptance;
the guest returns the virtio slot after the consumer advances.

With the rump host include tree built, run
`RAVEN_NETBSD=/path/to/netbsd sh tests/rump-host/check-bwfm.sh` to
feed the station a link event and a credit update built from pinned
NetBSD headers. The test stages the original headers and notices under
`build/rump-host-tests/bwfm`. It exercises the wire layout only.

## Consumer grants

`raven-init` reserves three `namespace_exact` entries in trusted manifests:

| Scheme | Consumer | Purpose |
|---|---|---|
| `wlan` | `netd` | Link information, one ring attachment and start |
| `btkbd` | `consd` | Read decoded console input |
| `air` | `wlan` | Simulated controller transport in QEMU only |

Scheme roots stay available for readiness. The provider asks the kernel
to check the immediate client of each protected request against its own
live registration. UID 0, prefixes, inherited names and registration do
not confer a direct grant. A child can inherit visibility but cannot use
its parent's grant to read a transferred console file. A missing grant
check returns `EACCES` before taking the ring or draining input.

The frame attachment carries `READ | WRITE | MAP`. Consumers are trusted
with the mapped bytes; changing consumers requires a fresh ring. This
check does not revoke existing mappings. The two hosted guests use a
test reader in the `consd` role to exercise file transfer and verify
exactly one decoded byte. The physical profile still runs probes only.

For the real console, enable the second reader with both
`args = ["consd", "btkbd"]` and `namespace_exact = ["btkbd"]` in the
trusted console manifest. The ordinary USB and UART readers run independently.
The Bluetooth provider checks the grant on open, read and input event
subscription. Each console open gets its own subscription, removed on
close. `pi4-btkbd-arm64` runs the real console and login reader with a
simulated authenticated keyboard and the USB keyboard service.

## Classic keyboard

`KeyboardService` owns one approved peer. Its private controller loop
feeds an ACL Connection Complete to `connect`, then passes complete
H4 events and ACL packets to `packet`. The trusted `Bonds` provider
handles storage and HCI Link Key Request replies. Console readers can
only read decoded bytes.

After authentication, encryption and bond confirmation, call `start_hid`
to initiate both channels or wait for the keyboard to initiate them.
Drain `flush_signal` while controller credits allow, stopping on `false`.
Its write callback must accept a complete H4 packet or return an error
before accepting any bytes. A partial write requires a transport reset.
The host must bound setup time and disconnect a stalled ACL link.

The service configures PSM 0x11 (control) before PSM 0x13 (interrupt).
Each endpoint must accept the other's configuration. Closing either
channel clears queued input and releases held keys. Wait for HCI
Disconnection Complete before reusing a handle. Each new ACL gets a
fresh local CID pair and requires fresh bond confirmation.

The current scope is Basic Mode, one signalling command per complete
unicast ACL packet, and the existing keyboard report ID 1 decoder.
Fragment reassembly, SDP, general HID report descriptors and physical
controller pairing remain outside these fixtures.

## Firmware after UFS pivot

The optional `firmware` feature provides `firmware::wifi` and
`firmware::bluetooth`. Pass the board's primary compatible and, for Wi-Fi,
the ChipCommon identity. The caller supplies its private buffer and checks
one monotonic deadline between synchronous file operations. A blocked
filesystem request still needs supervision by the host. Read the files
before beginning any hardware changes.

The reader checks the opened files for root ownership, regular type,
mode 0444, a single link, available space, complete reads and EOF.
It authenticates the inventory before opening payloads. The returned
`Wifi` or `Patch` borrows the verified data. The host still owns controller
reset, device deadlines, regulatory enforcement and transport access.

`Card::stage_wifi` requests the backplane clock and checks ChipCommon
again before using the AI enumeration ROM. The scan stops before the
remap register. Missing, duplicate or overlapping required cores fail
before reset. The host halts CR4, resets D11 and sizes TCM from both
bank groups before uploading and checking the code and calibration.
Failure after entering the passive sequence retires the card. Success
leaves CR4 halted. `Card::boot_wifi` additionally verifies the reset vector,
starts CR4, waits for HT and a matching SDPCM mailbox, and sends the
authenticated CLM over function 2. That sequence is exercised by the
simulated card. The physical profile still uses the identification probe.

`start_bluetooth` takes the exclusive AUX transport only after verifying
the HCD. Its deadline includes the file operations, each H4 exchange
and both controller settling delays. On `RecoveryRequired`, the host
must keep the device offline until platform recovery. The early probe
does not invoke this operation.

After bootstrap the platform owner can arm `Aux::receive_irq` and drain
bounded FIFO fragments when the UART source asserts. Only the private
controller channel may supply these fragments to `ControllerInput`.
The UART owner queues one complete outgoing H4 command or ACL packet
at a time. TX interrupts are enabled while bytes remain and masked when
the FIFO accepts the last byte. A failed transfer discards the suffix
and requires platform recovery before another packet can be queued.
Query `ControllerInput::open` after reset for BR/EDR ACL buffer size and
count. L2CAP signalling waits for the matching HCI completion; LE
advertisements can be observed through a separate callback.
Report a lost fragment as an error: the service releases held keys,
clears queued input and requires a fresh stream and link authentication.
`session::attach` joins the authenticated post-mount firmware loader to
that IRQ stream. It keeps both hardware handles with the platform owner
and exposes only the existing `btkbd:` console handler. The opt-in
attachment checks for an approved stored bond before enabling page scan.
It accepts an incoming ACL for that peer and rejects other addresses or
synchronous links. Command Status and the matching Connection Complete
are both required before starting authentication. The host answers the
Link Key Request via the private UART queue and checks that the controller
acknowledged the approved peer. It then requests encryption and reads its
key size. L2CAP remains blocked until both operations complete for the
current ACL and the key meets the BR/EDR minimum checked by NetBSD.

IRQ waits honor absolute HCI response deadlines. Only a matching event
advances the security sequence; quiet polls and unrelated traffic do not
extend its deadline. The controller supplies the connection accept
timeout, local command responses use the existing HCI command limit, and
over-the-air security phases use the BR/EDR LMP response limit. Expiry
retires the stream before any late event can authorize input.
When the transport fails, keep the bond but discard the live ACL, H4
parser, credit count and unread keys. After platform recovery, attach
again to reload firmware and negotiate fresh channel IDs. The physical
profile still identifies the controller only.

For the local AArch64 test, point `PI4_RADIO_STAGING` at the
`build/work-rpi4-0.1-release/src/build/aarch64/rootfs-staging` directory from a `rpi4-0.1-release` SD image
build. The fixture copies its package onto a separate UFS test disk and
starts a file-only probe after pivot. It supplies simulated identities
and checks an expired deadline and both one-byte-short budgets before
reading each radio's files with exactly the space they need. A simulated
SDIO card exercises CMD52 and CMD53, passive reset and TCM readback.
A simulated AUX FIFO injects overrun during transfer. An independent simulated
controller receives the complete patch, verifies its bytes against the
authenticated inventory and completes the final reset. Keep this
test disk private under the same distribution conditions as the package.

```sh
cargo test --locked -p pi4-radio --features firmware --lib
cargo xtask qtest --arch aarch64 --case tests/fixtures/pi4-radio/firmware.toml
```

## Protected keyboard bond

The default `protected-bonds` feature provides `ProtectedBonds` and a
guest `FileSlot`. The trusted controller owner takes a dedicated 32-byte
wrapping key and a private HCI reply callback. RustCrypto XChaCha20-Poly1305
authenticates the versioned context, peer address and link key. Each store
uses a fresh 24-byte nonce. A missing record permits explicit pairing;
bad metadata, unreadable records and authentication errors block it.

Provision a root-owned 0700 directory on a mounted volume under trusted
ancestors. Run one owner at a time. It stages a new 0600 file with
exclusive creation, flushes it, checks the destination again, renames,
flushes and verifies the record. A leftover `keyboard.new` blocks new
inserts until the operator resolves it. On commit failure disconnect the
ACL. On `forget`, always deliver returned key releases and check removal
status. If removal failed, retry before reapproval or restarting the owner:
the previous record can still exist. A failed flush leaves durability
uncertain. This design assumes a trusted filesystem and cannot detect
rollback to an earlier valid record.

`pi4-root-rw` uses a synthetic peer and separate processes on a UFS
test disk. A launcher passes a fresh pipe to each trusted worker and
holds the wrapping key across service restarts and filesystem remounts.
The key lasts for this run only. A board needs a separately provisioned
key source and restricted launcher grants before use. `pi4-hosted` and
`pi4-wpa-arm64` use the same encrypted format in memory for HID tests.
When building directly for `x86_64-unknown-none`, use the portable
backends selected by `xtask` and the guest build script:
`--cfg poly1305_force_soft --cfg chacha20_force_soft`.

```sh
cargo test --locked -p pi4-radio --lib
cargo xtask qtest --arch aarch64 --case pi4-root-rw
cargo xtask qtest --arch aarch64 --case pi4-wpa-arm64
cargo xtask qtest --arch aarch64 --case pi4-btkbd-arm64
cargo xtask qtest --arch x86_64 --case pi4-hosted
```
