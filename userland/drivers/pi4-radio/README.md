# Hosted Pi radio services

The WLAN service uses a private supplicant and a public Ethernet ring.
See [the WPA add-on](../../../addons/wpa/README.md) for the station
configuration and simulated AP.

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
cargo xtask qtest --arch x86_64 --case pi4-hosted
```
