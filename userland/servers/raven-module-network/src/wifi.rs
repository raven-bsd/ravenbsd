// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Wi-Fi management protocol shared by the Network Setup module and `wlan:manage`.
//!
//! The station management endpoint carries small binary commands and a tab-separated status
//! response. Passphrases are accepted only in memory, copied into a zeroizing command packet and
//! saved by the root-owned station only after a successful connection; they are never included in
//! errors, views, drafts, plans or logs. Status reports connected/current and saved SSIDs only.

use std::fmt::Write as _;

use zeroize::Zeroizing;

/// A scanned access point.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WifiNetwork {
    /// Raw SSID bytes, exactly as advertised.
    pub ssid: Vec<u8>,
    /// Stable display label used as the Setup table selection key.
    pub label: String,
    /// Signal strength in dBm.
    pub rssi_dbm: i32,
    /// Primary channel number.
    pub channel: u16,
    /// Primary channel frequency in MHz.
    pub frequency_mhz: u16,
    /// Display security label.
    pub security: String,
    /// Whether the station supports the security mode (WPA2-Personal/CCMP only).
    pub supported: bool,
}

/// Observed station status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WifiStatus {
    /// Whether the `wlan:manage` endpoint is available.
    pub available: bool,
    /// Unavailability detail or radio note.
    pub detail: Option<String>,
    /// Driver state: `idle`, `scanning`, `associating`, `authenticating`, `connected`, `failed`,
    /// `controller_fault` or `rf_disabled`.
    pub state: String,
    /// Current primary channel, when connected.
    pub channel: Option<u16>,
    /// Current primary frequency in MHz, when connected.
    pub frequency_mhz: Option<u16>,
    /// SSID of the current or retained station profile, when one is selected.
    pub current_ssid: Option<Vec<u8>>,
    /// Deduplicated saved profile SSIDs (credentials are never reported).
    pub saved_networks: Vec<Vec<u8>>,
    /// Deduplicated scan results (populated while idle).
    pub networks: Vec<WifiNetwork>,
}

impl WifiStatus {
    /// An unavailable endpoint with a user-facing explanation.
    #[must_use]
    pub fn unavailable(detail: impl Into<String>) -> Self {
        Self {
            available: false,
            detail: Some(detail.into()),
            state: "unavailable".to_owned(),
            channel: None,
            frequency_mhz: None,
            current_ssid: None,
            saved_networks: Vec::new(),
            networks: Vec::new(),
        }
    }

    /// Whether a scan request can be sent now.
    #[must_use]
    pub fn can_scan(&self) -> bool {
        self.available && matches!(self.state.as_str(), "idle" | "rf_disabled" | "failed")
    }
}

/// Validate a WPA2-Personal passphrase without retaining it.
pub fn validate_passphrase(passphrase: &str) -> Result<(), &'static str> {
    if !(8..=63).contains(&passphrase.len())
        || !passphrase.bytes().all(|byte| (32..=126).contains(&byte))
    {
        return Err("WPA2 passphrase must be 8–63 printable ASCII characters");
    }
    Ok(())
}

/// Encode a one-use connect command into a zeroizing packet.
pub fn connect_packet(
    ssid: &[u8],
    passphrase: &str,
    frequency: Option<u16>,
) -> Result<(Zeroizing<[u8; 100]>, usize), &'static str> {
    if !(1..=32).contains(&ssid.len()) {
        return Err("network name must be 1–32 bytes");
    }
    validate_passphrase(passphrase)?;
    if frequency == Some(0) {
        return Err("invalid primary frequency");
    }
    let end = 3 + ssid.len() + passphrase.len();
    let length = end + usize::from(frequency.is_some()) * 2;
    if length > 100 {
        return Err("Wi-Fi request is too large");
    }
    let mut packet = Zeroizing::new([0u8; 100]);
    packet[0] = b'C';
    packet[1] = ssid.len() as u8;
    packet[2] = passphrase.len() as u8;
    packet[3..3 + ssid.len()].copy_from_slice(ssid);
    packet[3 + ssid.len()..end].copy_from_slice(passphrase.as_bytes());
    if let Some(mhz) = frequency {
        packet[end..end + 2].copy_from_slice(&mhz.to_le_bytes());
    }
    Ok((packet, length))
}

/// Encode one single-byte station command (`S`, `D`, `R` or `F`).
pub fn simple_packet(command: u8) -> Option<(Zeroizing<[u8; 100]>, usize)> {
    if !matches!(command, b'S' | b'D' | b'R' | b'F') {
        return None;
    }
    let mut packet = Zeroizing::new([0u8; 100]);
    packet[0] = command;
    Some((packet, 1))
}

/// Encode a forget command for one saved profile, or the current profile when `ssid` is `None`.
pub fn forget_packet(ssid: Option<&[u8]>) -> Result<(Zeroizing<[u8; 100]>, usize), &'static str> {
    let mut packet = Zeroizing::new([0u8; 100]);
    packet[0] = b'F';
    let Some(ssid) = ssid else {
        return Ok((packet, 1));
    };
    if !(1..=32).contains(&ssid.len()) {
        return Err("network name must be 1–32 bytes");
    }
    packet[1] = ssid.len() as u8;
    packet[2..2 + ssid.len()].copy_from_slice(ssid);
    Ok((packet, 2 + ssid.len()))
}

/// Escape an SSID for human display while keeping every raw byte distinguishable.
pub fn display_ssid(ssid: &[u8]) -> String {
    let mut display = String::new();
    for &byte in ssid {
        if byte == b'\\' {
            display.push_str("\\\\");
        } else if (32..=126).contains(&byte) {
            display.push(byte as char);
        } else {
            let _ = write!(display, "\\x{byte:02x}");
        }
    }
    display
}

/// Stable table label for one AP (SSID plus primary frequency).
#[must_use]
pub fn network_label(ssid: &[u8], frequency_mhz: u16) -> String {
    format!("{} ({frequency_mhz} MHz)", display_ssid(ssid))
}

/// Decode the driver's escaped SSID text into raw bytes.
pub fn decode_ssid(text: &str) -> Result<Vec<u8>, String> {
    let bytes = text.as_bytes();
    let mut ssid = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte != b'\\' {
            ssid.push(byte);
            index += 1;
            continue;
        }
        let Some(&next) = bytes.get(index + 1) else {
            return Err(String::from("SSID ends with an escape"));
        };
        if next == b'\\' {
            ssid.push(b'\\');
            index += 2;
            continue;
        }
        if next != b'x' {
            return Err(String::from("SSID contains an unsupported escape"));
        }
        let Some(high) = bytes.get(index + 2).copied().and_then(hex_nibble) else {
            return Err(String::from("SSID contains a malformed hex escape"));
        };
        let Some(low) = bytes.get(index + 3).copied().and_then(hex_nibble) else {
            return Err(String::from("SSID contains a malformed hex escape"));
        };
        ssid.push((high << 4) | low);
        index += 4;
    }
    Ok(ssid)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Encode bytes as lowercase hexadecimal for draft selection state.
#[must_use]
pub fn hex_encode(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// Decode lowercase or uppercase hexadecimal bytes.
#[must_use]
pub fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let high = hex_nibble(pair[0])?;
        let low = hex_nibble(pair[1])?;
        out.push((high << 4) | low);
    }
    Some(out)
}

/// Parse one `wlan:manage` status response.
pub fn parse_status(text: &str) -> Result<WifiStatus, String> {
    let mut lines = text.lines();
    let first = lines.next().unwrap_or_default().trim();
    let state = match first {
        "RF disabled" => "rf_disabled",
        "idle" | "scanning" | "associating" | "authenticating" | "connected" | "failed" => first,
        "controller fault" => "controller_fault",
        "" => return Err(String::from("empty Wi-Fi status")),
        other => return Err(format!("unrecognized Wi-Fi state `{other}`")),
    };
    let mut status = WifiStatus {
        available: true,
        detail: None,
        state: state.to_owned(),
        channel: None,
        frequency_mhz: None,
        current_ssid: None,
        saved_networks: Vec::new(),
        networks: Vec::new(),
    };
    for line in lines {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("ch ")
            && let Some((channel, frequency)) = rest.split_once('\t')
            && let Some(frequency) = frequency.strip_suffix(" MHz")
            && let (Ok(channel), Ok(frequency)) =
                (channel.trim().parse::<u16>(), frequency.trim().parse::<u16>())
        {
            status.channel = Some(channel);
            status.frequency_mhz = Some(frequency);
            continue;
        }
        if let Some(ssid_text) = line.strip_prefix("ssid\t") {
            status.current_ssid = Some(parse_status_ssid(ssid_text)?);
            continue;
        }
        if let Some(ssid_text) = line.strip_prefix("saved\t") {
            let ssid = parse_status_ssid(ssid_text)?;
            if !status.saved_networks.iter().any(|saved| saved == &ssid) {
                status.saved_networks.push(ssid);
            }
            continue;
        }
        if state == "idle" {
            let network = parse_network_line(line)?;
            merge_network(&mut status.networks, network);
        }
    }
    Ok(status)
}

fn parse_status_ssid(text: &str) -> Result<Vec<u8>, String> {
    let ssid = decode_ssid(text)?;
    if ssid.is_empty() || ssid.len() > 32 {
        return Err(String::from("status contains an invalid SSID"));
    }
    Ok(ssid)
}

fn parse_network_line(line: &str) -> Result<WifiNetwork, String> {
    let mut fields = line.split('\t');
    let ssid_text = fields
        .next()
        .ok_or_else(|| String::from("scan row has no SSID"))?;
    let signal = fields
        .next()
        .ok_or_else(|| String::from("scan row has no signal"))?;
    let channel = fields
        .next()
        .ok_or_else(|| String::from("scan row has no channel"))?;
    let frequency = fields
        .next()
        .ok_or_else(|| String::from("scan row has no frequency"))?;
    let security = fields
        .next()
        .ok_or_else(|| String::from("scan row has no security"))?;
    let ssid = decode_ssid(ssid_text)?;
    if ssid.is_empty() {
        return Err(String::from("scan row has an empty SSID"));
    }
    let rssi_dbm = signal
        .strip_suffix(" dBm")
        .and_then(|value| value.trim().parse::<i32>().ok())
        .ok_or_else(|| String::from("scan row has an invalid signal value"))?;
    let channel = channel
        .strip_prefix("ch ")
        .and_then(|value| value.trim().parse::<u16>().ok())
        .ok_or_else(|| String::from("scan row has an invalid channel"))?;
    let frequency_mhz = frequency
        .strip_suffix(" MHz")
        .and_then(|value| value.trim().parse::<u16>().ok())
        .ok_or_else(|| String::from("scan row has an invalid frequency"))?;
    let (security, supported) = match security {
        "RSN" => ("WPA2", true),
        "unsupported" => ("Unsupported", false),
        other => (other, false),
    };
    Ok(WifiNetwork {
        label: network_label(&ssid, frequency_mhz),
        ssid,
        rssi_dbm,
        channel,
        frequency_mhz,
        security: security.to_owned(),
        supported,
    })
}

fn merge_network(networks: &mut Vec<WifiNetwork>, candidate: WifiNetwork) {
    if let Some(existing) = networks.iter_mut().find(|network| {
        network.ssid == candidate.ssid && network.frequency_mhz == candidate.frequency_mhz
    }) {
        let replace = (candidate.supported && !existing.supported)
            || (candidate.supported == existing.supported && candidate.rssi_dbm > existing.rssi_dbm);
        if replace {
            *existing = candidate;
        }
    } else {
        networks.push(candidate);
    }
}

#[cfg(target_os = "ravenbsd")]
mod live {
    use raven_proto_net::Errno;
    use raven_scheme::Client;

    use raven_setup::wire::{ErrorCode, ProtocolError};

    use super::{
        WifiStatus, connect_packet, forget_packet, parse_status, simple_packet,
    };

    const WLAN_MANAGE: &str = "wlan:manage";
    const READ_WRITE: u32 = 3;

    fn unavailable(error: Errno) -> WifiStatus {
        let detail = match error {
            Errno::ENOENT => String::from(
                "Wi-Fi radio service is not running (wlan:manage is not registered)",
            ),
            Errno::EACCES | Errno::EPERM => String::from("Wi-Fi control requires root privileges"),
            other => format!("Wi-Fi is unavailable: {}", other.description()),
        };
        WifiStatus::unavailable(detail)
    }

    fn open_failure(error: Errno) -> ProtocolError {
        let (code, message) = match error {
            Errno::EACCES | Errno::EPERM => (
                ErrorCode::Unavailable,
                String::from("Wi-Fi control requires root privileges"),
            ),
            Errno::ENOENT => (
                ErrorCode::Unavailable,
                String::from("Wi-Fi radio service is not running (wlan:manage is not registered)"),
            ),
            other => (
                ErrorCode::Unavailable,
                format!("Wi-Fi is unavailable: {}", other.description()),
            ),
        };
        ProtocolError::new(code, message)
    }

    fn command_failure(error: Errno) -> ProtocolError {
        let message = match error {
            Errno::EBUSY => {
                String::from("Wi-Fi is busy; wait for the current scan or connection attempt")
            }
            Errno::ENOENT => {
                String::from("The selected network is not available; scan again")
            }
            Errno::EPERM => String::from(
                "Wi-Fi radio is disabled; configure the regulatory country or restart the radio",
            ),
            Errno::EACCES => String::from("Wi-Fi control requires root privileges"),
            Errno::EIO => String::from("Wi-Fi controller fault"),
            Errno::EINVAL => String::from("Invalid Wi-Fi request or credentials"),
            other => format!("Wi-Fi request failed: {}", other.description()),
        };
        ProtocolError::new(ErrorCode::Apply, message)
    }

    pub(crate) fn status() -> WifiStatus {
        let client = Client::new();
        let handle = match client.open(WLAN_MANAGE, READ_WRITE) {
            Ok(handle) => handle,
            Err(error) => return unavailable(error),
        };
        let mut buffer = vec![0u8; 32 * 1024];
        let read = client.read(handle, 0, &mut buffer);
        let _ = client.close(handle);
        let read = match read {
            Ok(read) => read,
            Err(error) => return unavailable(error),
        };
        match core::str::from_utf8(buffer.get(..read).unwrap_or_default())
            .ok()
            .and_then(|text| parse_status(text).ok())
        {
            Some(status) => status,
            None => WifiStatus::unavailable("Wi-Fi returned an invalid status response"),
        }
    }

    fn send(packet: &[u8]) -> Result<(), ProtocolError> {
        let client = Client::new();
        let handle = client.open(WLAN_MANAGE, READ_WRITE).map_err(open_failure)?;
        let result = client.write(handle, 0, packet);
        let _ = client.close(handle);
        match result {
            Ok(written) if written == packet.len() => Ok(()),
            Ok(_) => Err(ProtocolError::new(
                ErrorCode::Apply,
                "incomplete Wi-Fi request",
            )),
            Err(error) => Err(command_failure(error)),
        }
    }

    pub(crate) fn scan() -> Result<(), ProtocolError> {
        let (packet, length) = simple_packet(b'S').expect("valid simple command");
        send(&packet[..length])
    }

    pub(crate) fn connect(
        ssid: &[u8],
        passphrase: &str,
        frequency: Option<u16>,
    ) -> Result<(), ProtocolError> {
        let (packet, length) = connect_packet(ssid, passphrase, frequency)
            .map_err(|message| ProtocolError::new(ErrorCode::Validation, message))?;
        send(&packet[..length])
    }

    pub(crate) fn disconnect() -> Result<(), ProtocolError> {
        let (packet, length) = simple_packet(b'D').expect("valid simple command");
        send(&packet[..length])
    }

    pub(crate) fn reconnect() -> Result<(), ProtocolError> {
        let (packet, length) = simple_packet(b'R').expect("valid simple command");
        send(&packet[..length])
    }

    pub(crate) fn forget(ssid: Option<&[u8]>) -> Result<(), ProtocolError> {
        let (packet, length) = forget_packet(ssid)
            .map_err(|message| ProtocolError::new(ErrorCode::Validation, message))?;
        send(&packet[..length])
    }
}

#[cfg(not(target_os = "ravenbsd"))]
mod live {
    use raven_setup::wire::{ErrorCode, ProtocolError};

    use super::WifiStatus;

    pub(crate) fn status() -> WifiStatus {
        WifiStatus::unavailable("live Wi-Fi control requires the RavenBSD wlan: service")
    }

    pub(crate) fn scan() -> Result<(), ProtocolError> {
        Err(ProtocolError::new(
            ErrorCode::Unsupported,
            "live Wi-Fi control requires the RavenBSD wlan: service",
        ))
    }

    pub(crate) fn connect(
        _ssid: &[u8],
        _passphrase: &str,
        _frequency: Option<u16>,
    ) -> Result<(), ProtocolError> {
        Err(ProtocolError::new(
            ErrorCode::Unsupported,
            "live Wi-Fi control requires the RavenBSD wlan: service",
        ))
    }

    pub(crate) fn disconnect() -> Result<(), ProtocolError> {
        Err(ProtocolError::new(
            ErrorCode::Unsupported,
            "live Wi-Fi control requires the RavenBSD wlan: service",
        ))
    }

    pub(crate) fn reconnect() -> Result<(), ProtocolError> {
        Err(ProtocolError::new(
            ErrorCode::Unsupported,
            "live Wi-Fi control requires the RavenBSD wlan: service",
        ))
    }

    pub(crate) fn forget(_ssid: Option<&[u8]>) -> Result<(), ProtocolError> {
        Err(ProtocolError::new(
            ErrorCode::Unsupported,
            "live Wi-Fi control requires the RavenBSD wlan: service",
        ))
    }
}

pub(crate) use live::{connect, disconnect, forget, reconnect, scan, status};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_parses_connected_channel_ssid_and_saved_profiles() {
        let status = parse_status(
            "connected\nch 6\t2437 MHz\nssid\tHome\\x20Net\nsaved\tHome\\x20Net\nsaved\tCafé\\x20\\x5c\n",
        )
        .unwrap();
        assert!(status.available);
        assert_eq!(status.state, "connected");
        assert_eq!(status.channel, Some(6));
        assert_eq!(status.frequency_mhz, Some(2437));
        assert_eq!(status.current_ssid.as_deref(), Some(b"Home Net".as_slice()));
        assert_eq!(
            status.saved_networks,
            vec![b"Home Net".to_vec(), b"Caf\xc3\xa9 \\".to_vec()]
        );
        assert!(status.networks.is_empty());
    }

    #[test]
    fn status_deduplicates_saved_profiles_and_rejects_invalid_ssids() {
        let status = parse_status(
            "idle\nsaved\tHome\nsaved\tHome\nHome\t-52 dBm\tch 6\t2437 MHz\tRSN\n",
        )
        .unwrap();
        assert_eq!(status.saved_networks, vec![b"Home".to_vec()]);
        assert_eq!(status.networks.len(), 1);
        assert!(parse_status("connected\nssid\t\n").is_err());
        assert!(parse_status("connected\nssid\t123456789012345678901234567890123\n").is_err());
        assert!(parse_status("connected\nssid\tBad\\q\n").is_err());
    }

    #[test]
    fn forget_packet_targets_current_or_specific_ssid() {
        let (packet, length) = forget_packet(None).unwrap();
        assert_eq!(length, 1);
        assert_eq!(&packet[..1], b"F");
        let (packet, length) = forget_packet(Some(b"a\0b")).unwrap();
        assert_eq!(length, 5);
        assert_eq!(&packet[..5], &[b'F', 3, b'a', 0, b'b']);
        assert!(forget_packet(Some(b"")).is_err());
        assert!(forget_packet(Some(&[1u8; 33])).is_err());
        assert!(simple_packet(b'P').is_none());
    }

    #[test]
    fn idle_scan_results_parse_escaped_ssids_and_security() {
        let status = parse_status(
            "idle\n\
             Home\\x20Net\t-52 dBm\tch 6\t2437 MHz\tRSN\n\
             Guest\t-70 dBm\tch 36\t5180 MHz\tunsupported\n\
             Bad\\x5cName\t-60 dBm\tch 1\t2412 MHz\tRSN\n",
        )
        .unwrap();
        assert_eq!(status.state, "idle");
        assert_eq!(status.networks.len(), 3);
        assert_eq!(status.networks[0].ssid, b"Home Net");
        assert_eq!(status.networks[0].label, "Home Net (2437 MHz)");
        assert_eq!(status.networks[0].security, "WPA2");
        assert!(status.networks[0].supported);
        assert_eq!(status.networks[1].rssi_dbm, -70);
        assert_eq!(status.networks[1].channel, 36);
        assert_eq!(status.networks[1].frequency_mhz, 5180);
        assert!(!status.networks[1].supported);
        assert_eq!(status.networks[2].ssid, b"Bad\\Name");
    }

    #[test]
    fn duplicate_scan_rows_keep_supported_strongest_entry() {
        let status = parse_status(
            "idle\n\
             Same\t-70 dBm\tch 6\t2437 MHz\tRSN\n\
             Same\t-40 dBm\tch 6\t2437 MHz\tRSN\n\
             Same\t-20 dBm\tch 6\t2437 MHz\tunsupported\n",
        )
        .unwrap();
        assert_eq!(status.networks.len(), 1);
        assert_eq!(status.networks[0].rssi_dbm, -40);
        assert!(status.networks[0].supported);
    }

    #[test]
    fn malformed_status_and_ssid_escapes_are_rejected() {
        assert!(parse_status("").is_err());
        assert!(parse_status("mystery\n").is_err());
        assert!(parse_status("idle\nNetwork\t-50 dBm\tch 1\t2412 MHz\n").is_err());
        assert!(parse_status("idle\nBad\\q\t-50 dBm\tch 1\t2412 MHz\tRSN\n").is_err());
        assert!(decode_ssid("bad\\").is_err());
        assert!(decode_ssid("bad\\x0").is_err());
        assert_eq!(decode_ssid("A\\x00B\\\\C").unwrap(), b"A\0B\\C");
    }

    #[test]
    fn connect_packet_encodes_ssid_passphrase_and_optional_frequency() {
        let (packet, length) = connect_packet(b"Home Net", "password1", Some(2437)).unwrap();
        assert_eq!(length, 3 + 8 + 9 + 2);
        assert_eq!(&packet[..3], &[b'C', 8, 9]);
        assert_eq!(&packet[3..11], b"Home Net");
        assert_eq!(&packet[11..20], b"password1");
        assert_eq!(&packet[20..22], &2437u16.to_le_bytes());
        let (packet, length) = connect_packet(&[0x01, 0x02], "password1", None).unwrap();
        assert_eq!(length, 3 + 2 + 9);
        assert_eq!(&packet[3..5], &[0x01, 0x02]);
    }

    #[test]
    fn invalid_credentials_are_rejected_without_echoing_values() {
        assert!(connect_packet(b"", "password1", None).is_err());
        let error = connect_packet(b"Home", "short", None).unwrap_err();
        assert!(!error.contains("short"));
        assert!(connect_packet(b"Home", "bad\u{7f}password", None).is_err());
        assert!(validate_passphrase("goodpass").is_ok());
    }

    #[test]
    fn ssid_hex_round_trips_binary_bytes() {
        let bytes = [0u8, 31, 32, b'\\', b'x', 0xff];
        assert_eq!(hex_decode(&hex_encode(&bytes)).unwrap(), bytes);
        assert!(hex_decode("abc").is_none());
        assert_eq!(display_ssid(b"a\\b\x01"), "a\\\\b\\x01");
    }
}
