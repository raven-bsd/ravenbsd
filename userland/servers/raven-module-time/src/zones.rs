// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Embedded IANA TZif zones used by the Date & Time module.

/// One embedded IANA time zone.
pub struct Zone {
    /// IANA zone identifier.
    pub id: &'static str,
    /// TZif bytes loaded from the vendored tzdata snapshot.
    pub bytes: &'static [u8],
}

macro_rules! zone {
    ($id:literal, $path:literal) => {
        Zone {
            id: $id,
            bytes: include_bytes!(concat!("../zones/", $path)),
        }
    };
}

/// Embedded zones, with UTC first.
pub static ZONES: &[Zone] = &[
    zone!("UTC", "UTC"),
    zone!("Europe/Helsinki", "Europe/Helsinki"),
    zone!("Europe/London", "Europe/London"),
    zone!("Europe/Berlin", "Europe/Berlin"),
    zone!("Europe/Paris", "Europe/Paris"),
    zone!("Europe/Madrid", "Europe/Madrid"),
    zone!("Europe/Rome", "Europe/Rome"),
    zone!("Europe/Amsterdam", "Europe/Amsterdam"),
    zone!("Europe/Brussels", "Europe/Brussels"),
    zone!("Europe/Lisbon", "Europe/Lisbon"),
    zone!("Europe/Warsaw", "Europe/Warsaw"),
    zone!("Europe/Stockholm", "Europe/Stockholm"),
    zone!("Europe/Oslo", "Europe/Oslo"),
    zone!("Europe/Copenhagen", "Europe/Copenhagen"),
    zone!("Europe/Athens", "Europe/Athens"),
    zone!("Europe/Bucharest", "Europe/Bucharest"),
    zone!("Europe/Prague", "Europe/Prague"),
    zone!("Europe/Vienna", "Europe/Vienna"),
    zone!("Europe/Zurich", "Europe/Zurich"),
    zone!("Europe/Dublin", "Europe/Dublin"),
    zone!("Europe/Kyiv", "Europe/Kyiv"),
    zone!("Europe/Istanbul", "Europe/Istanbul"),
    zone!("Europe/Moscow", "Europe/Moscow"),
    zone!("America/New_York", "America/New_York"),
    zone!("America/Chicago", "America/Chicago"),
    zone!("America/Denver", "America/Denver"),
    zone!("America/Los_Angeles", "America/Los_Angeles"),
    zone!("America/Phoenix", "America/Phoenix"),
    zone!("America/Anchorage", "America/Anchorage"),
    zone!("Pacific/Honolulu", "Pacific/Honolulu"),
    zone!("America/Toronto", "America/Toronto"),
    zone!("America/Vancouver", "America/Vancouver"),
    zone!("America/Mexico_City", "America/Mexico_City"),
    zone!("America/Sao_Paulo", "America/Sao_Paulo"),
    zone!(
        "America/Argentina/Buenos_Aires",
        "America/Argentina/Buenos_Aires"
    ),
    zone!("Asia/Tokyo", "Asia/Tokyo"),
    zone!("Asia/Seoul", "Asia/Seoul"),
    zone!("Asia/Shanghai", "Asia/Shanghai"),
    zone!("Asia/Hong_Kong", "Asia/Hong_Kong"),
    zone!("Asia/Singapore", "Asia/Singapore"),
    zone!("Asia/Kolkata", "Asia/Kolkata"),
    zone!("Asia/Dubai", "Asia/Dubai"),
    zone!("Asia/Jerusalem", "Asia/Jerusalem"),
    zone!("Africa/Cairo", "Africa/Cairo"),
    zone!("Africa/Johannesburg", "Africa/Johannesburg"),
    zone!("Africa/Lagos", "Africa/Lagos"),
    zone!("Australia/Sydney", "Australia/Sydney"),
    zone!("Australia/Perth", "Australia/Perth"),
    zone!("Pacific/Auckland", "Pacific/Auckland"),
];

/// Find an embedded zone by IANA identifier.
pub fn find(id: &str) -> Option<&'static Zone> {
    ZONES.iter().find(|zone| zone.id == id)
}

/// All available zone identifiers in display order.
pub fn ids() -> Vec<String> {
    ZONES.iter().map(|zone| zone.id.to_owned()).collect()
}
