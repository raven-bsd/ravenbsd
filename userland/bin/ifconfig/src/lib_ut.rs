// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests for `ifconfig` argument parsing.

use super::*;

#[test]
fn wifi_commands_never_take_secrets_on_argv() {
    for action in [
        "scan",
        "connect",
        "status",
        "disconnect",
        "forget",
        "reconnect",
    ] {
        assert_eq!(parse(&["wlan0", action]), Ok(Command::Wifi(action)));
        assert!(parse(&["wlan0", action, "network", "passphrase"]).is_err());
        assert!(parse(&["eth0", action]).is_err());
    }
}

#[test]
fn frequency_selection_is_explicit_and_never_takes_a_secret() {
    assert_eq!(
        parse(&["wlan0", "connect", "freq", "5180"]),
        Ok(Command::WifiAt(5180))
    );
    for bad in ["0", "-1", "65536", "5GHz", ""] {
        assert!(parse(&["wlan0", "connect", "freq", bad]).is_err());
    }
    assert!(parse(&["wlan0", "connect", "freq", "5180", "password"]).is_err());
    let mut packet = [0; 100];
    let n = wifi_credentials_at(&mut packet, " a ", " 123456 ", Some(5180)).unwrap();
    assert_eq!(&packet[..n], b"C\x03\x08 a  123456 \x3c\x14");
    let n = wifi_credentials_at(&mut packet, &"s".repeat(32), &"p".repeat(63), Some(2412)).unwrap();
    assert_eq!(n, packet.len());
}

#[test]
fn wifi_credentials_bind_the_exact_selection_and_preserve_spaces() {
    let mut packet = [0; 98];
    assert!(wifi_credentials(&mut packet, "", "12345678").is_err());
    assert!(wifi_credentials(&mut packet, "a", "1234567").is_err());
    assert!(wifi_credentials(&mut packet, "a", "12345678\n").is_err());
    assert!(wifi_credentials(&mut packet, &"x".repeat(33), "12345678").is_err());
    let n = wifi_credentials(&mut packet, " a ", " 123456 ").unwrap();
    assert_eq!(&packet[..n], b"C\x03\x08 a  123456 ");
}

#[test]
fn no_arguments_lists_interfaces() {
    assert_eq!(parse(&[]), Ok(Command::List));
}

#[test]
fn one_name_selects_an_interface() {
    assert_eq!(parse(&["lo"]), Ok(Command::Get("lo")));
    assert_eq!(parse(&["eth0"]), Ok(Command::Get("eth0")));
    assert_eq!(parse(&[""]), Ok(Command::List));
}

#[test]
fn address_and_state_commands_parse() {
    assert_eq!(
        parse(&["lo", "10.1.2.3/24"]),
        Ok(Command::SetAddress("lo", [10, 1, 2, 3], 24))
    );
    assert_eq!(
        parse(&["lo", "127.0.0.1"]),
        Ok(Command::SetAddress("lo", [127, 0, 0, 1], 24))
    );
    assert_eq!(parse(&["lo", "up"]), Ok(Command::SetState("lo", true)));
    assert_eq!(parse(&["lo", "down"]), Ok(Command::SetState("lo", false)));
}

#[test]
fn malformed_inputs_are_errors() {
    assert_eq!(parse(&["lo", "300.1.1.1/24"]), Err(ParseError::BadAddress));
    assert_eq!(parse(&["lo", "1.2.3/24"]), Err(ParseError::BadAddress));
    assert_eq!(parse(&["lo", "1.2.3.4/33"]), Err(ParseError::BadPrefix));
    assert_eq!(parse(&["bad name", "up"]), Err(ParseError::Usage));
    assert_eq!(parse(&["lo", "up", "extra"]), Err(ParseError::Usage));
}

#[test]
fn netmask_and_flags_format() {
    assert_eq!(netmask(0), [0, 0, 0, 0]);
    assert_eq!(netmask(8), [255, 0, 0, 0]);
    assert_eq!(netmask(24), [255, 255, 255, 0]);
    assert_eq!(netmask(32), [255, 255, 255, 255]);
    assert_eq!(flags_text(7), "UP,LINK_UP,LOOPBACK");
    assert_eq!(flags_text(0), "");
}
