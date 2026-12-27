<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->

# Hosted WPA2-Personal

`raven-wpa` implements `pi4_radio::wlan::Supplicant` with the RSN state
machine from NetBSD's import of wpa_supplicant 2.11. For `rpi4-0.1-release`,
xtask supplies the SHA-256-verified hostap files in `RAVEN_WPA_DIST`.
For standalone fixture builds `build.sh` extracts
`external/bsd/wpa/dist` at Git tree `5e0f77109747a104000f640029b2e94f9b66a504`
from the local NetBSD donor. Set `RAVEN_NETBSD` if the checkout is outside
the standard `ravenbsd-resources` directory. The build retains the original
sources and license in the Cargo output directory. The QEMU fixtures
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

## Provisioning a pinned network

The trusted launcher supplies a dedicated, independently generated WLAN
wrapping key. Keep it separate from the Bluetooth key and the filesystem.
Use a private `pi4_radio::storage::FileSlot<RECORD_LEN>` named `wlan`
inside a root-owned 0700 directory under trusted ancestors. Serialize the
provisioner, station and deletion worker. A stale `wlan.new` requires
operator resolution.

1. Fill a one-use pipe, close its writer before spawn, and map the read
   end only into the trusted worker. The provisioning message is 96 bytes:
   32 wrapping-key bytes, a one-byte passphrase length and 63 bytes of
   printable ASCII padded with zeroes. Wipe the launcher's temporary
   message. `storage::receive::<96>` checks the exact length and EOF,
   closes the handle and returns a zeroizing buffer.
2. `credentials::Network::provision_message` derives the PMK using hostap
   and publishes one 0600 record with the shared radio storage code. The
   72 bytes are a fresh 24-byte XChaCha20-Poly1305 nonce, 32 encrypted
   PMK bytes and a 16-byte tag. Authenticated context includes the format,
   security mode, BSSID, SSID length and exact SSID bytes. Supply the
   pinned identity separately. Existing records block replacement.
3. Give a fresh station only the 32-byte wrapping key through a new pipe.
   Pass `Network::new(slot, storage::receive::<32>(fd)?)` to
   `Wpa::from_profile` with the selected network and beacon RSNE. Missing
   or damaged credentials and a different network fail before association.
4. Stop the station and clear firmware keys before `Network::forget`.
   Check its result before re-provisioning. A failed flush leaves the
   on-disk state uncertain. Deletion cannot revoke an already running
   station, securely erase past media contents or prevent rollback.

The fixture launcher keeps its key across UFS remounts and worker exits.
Cold-boot key custody and the physical controller are still pending.
Keep real secrets out of manifests, logs, images and command lines.

## Tests

```sh
cargo test --locked -p pi4-radio --lib
cargo test --locked --manifest-path addons/wpa/Cargo.toml --features simulated-ap --target-dir build/wpa-host
cargo xtask qtest --arch aarch64 --case pi4-wpa-arm64
cargo xtask qtest --arch aarch64 --case pi4-root-rw
cargo xtask qtest --arch x86_64 --case pi4-hosted
```

Only `simulated-ap` links hostapd's authenticator, test credentials and
in-memory key slots. The fixture checks both ends' installed keys, requires
the authenticator's rejection callback for a wrong passphrase, and can
shorten an existing donor deadline to test timeouts. Both hosted guests
restore an in-memory encrypted profile for the successful exchange, rekey,
reconnect and DHCP, DNS selection and gateway ICMP over virtio. Ordinary
Ethernet frames on this test transport are unencrypted. `pi4-root-rw`
uses separate worker processes and UFS for provisioning, authentication
after remount, and deletion. The test AP and launcher use synthetic
inputs. Keep the fixtures out of board images.
