# Hosted WPA2-Personal

`raven-wpa` implements `pi4_radio::wlan::Supplicant` with the RSN state
machine from NetBSD's import of wpa_supplicant 2.11. `build.sh` extracts
`external/bsd/wpa/dist` at Git tree `5e0f77109747a104000f640029b2e94f9b66a504`
from the local NetBSD donor. Set `RAVEN_NETBSD` if the checkout is outside
the standard `ravenbsd-resources` directory. The build retains the original
sources and license in the Cargo output directory. Both QEMU fixtures
include the donor README and COPYING at `/usr/share/licenses/hostap`.

The station accepts one BSSID, a beacon RSN element, a 1–32 byte SSID
and an 8–63 byte printable ASCII passphrase. It requires WPA2-PSK with
CCMP for both pairwise and group traffic. Mixed modes and mandatory
protected management frames are outside this configuration. The caller
owns and must erase its input credentials after configuration.

Run one station per driver process: the donor timeout queue is global.
Supply a private `KeyStore` that acknowledges both installs, honors the
receive sequence counter, and clears controller keys on revocation.
Process SDPCM packets with `Wlan::receive`, drive `Wlan::flush_eapol`
when transmit credits are available, and call `Wlan::poll_auth` on
timer wakeups even if no packets arrive. A ten-second deadline covers
the exchange through the final SDPCM send. A stalled or failed exchange
revokes authorization and clears pending replies. No keys or EAPOL
messages pass through the public frame ring.

## Tests

```sh
cargo test --locked -p pi4-radio --lib
cargo test --locked --manifest-path addons/wpa/Cargo.toml --features simulated-ap --target-dir build/wpa-host
cargo xtask qtest --arch aarch64 --case pi4-wpa-arm64
cargo xtask qtest --arch x86_64 --case pi4-hosted
```

Only `simulated-ap` links hostapd's authenticator, test credentials and
in-memory key slots. The fixture checks both ends' installed keys, requires
the authenticator's rejection callback for a wrong passphrase, and can
shorten an existing donor deadline to test timeouts. The AArch64 guest
also runs the Classic HID reconnect test. The x86_64 guest uses the same WLAN
ring and SDPCM sequence numbers for DHCP, DNS selection and gateway ICMP
over a virtio transport. Ordinary Ethernet frames on this test transport
are unencrypted. Neither guest exercises RF, BCM firmware key storage,
or a persistent credential service. Keep the fixture out of board images.
