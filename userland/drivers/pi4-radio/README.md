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
Fragment reassembly, SDP, general HID report descriptors, physical
controller pairing and persistent bond storage remain outside this
fixture. The guest uses a synthetic in-memory bond.

```sh
cargo test --locked -p pi4-radio --lib hid::
cargo xtask qtest --arch aarch64 --case pi4-wpa-arm64
cargo xtask qtest --arch x86_64 --case pi4-hosted
```
