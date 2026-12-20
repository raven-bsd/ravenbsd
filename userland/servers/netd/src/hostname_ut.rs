// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

use super::*;

const NAME: &str = "pi4-test";

#[test]
fn denied_hostname_is_not_retried_per_poll() {
    let mut publication = Hostname::default();
    let mut opens = 0;
    let mut errors = Vec::new();
    for now in (0..10_000).map(|_| 100).chain([1_100, 61_100, 3_600_100]) {
        let result = publication.apply(now, NAME, |_| {
            opens += 1;
            Err(Errno::EACCES)
        });
        if let Some(result) = result {
            errors.push(result);
        }
    }
    assert_eq!(opens, 1, "permanent denial must stop publication");
    assert_eq!(errors, [Err(Errno::EACCES)]);
}

#[test]
fn short_hostname_write_is_not_success() {
    for length in [0, NAME.len() - 1] {
        let mut publication = Hostname::default();
        let first = publication.apply(0, NAME, |_| Ok(length));
        assert_ne!(
            first,
            Some(Ok(())),
            "accepted {length} bytes as a complete hostname"
        );
        let retry = publication.apply(1_000, NAME, |bytes| {
            assert_eq!(bytes, NAME.as_bytes(), "sysd replaces the whole value");
            Ok(bytes.len())
        });
        assert_eq!(retry, Some(Ok(())));
    }
}

#[test]
fn late_provider_recovers_without_packet_driven_retries() {
    let mut publication = Hostname::default();
    let mut attempts = Vec::new();
    let mut successes = 0;
    for now in 0..10_000 {
        let result = publication.apply(now, NAME, |bytes| {
            attempts.push(now);
            match now {
                0 => Err(Errno::ENOENT),
                1_000 => Err(Errno::EIO),
                _ => Ok(bytes.len()),
            }
        });
        if result == Some(Ok(())) {
            successes += 1;
        }
    }
    assert_eq!(attempts, [0, 1_000, 3_000]);
    assert_eq!(successes, 1);
}

#[test]
fn successful_hostname_is_published_once() {
    let mut publication = Hostname::default();
    let mut writes = 0;
    for now in [0, 1, 1_000, 60_000] {
        let result = publication.apply(now, NAME, |bytes| {
            assert_eq!(bytes, NAME.as_bytes());
            writes += 1;
            Ok(bytes.len())
        });
        assert_eq!(result, (now == 0).then_some(Ok(())));
    }
    assert_eq!(writes, 1);
}
