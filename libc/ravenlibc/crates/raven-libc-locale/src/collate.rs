// SPDX-License-Identifier: MIT
// RavenBSD: transpiled from the pinned donor; see PROVENANCE.toml.
// Copyright (c) 2005-2020 Rich Felker, et al.
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//
// RavenBSD: code-point collation from musl:src/locale/{strcoll,strxfrm,wcscoll,wcsxfrm}.c @
// 7813e9119eb5fe681b6750b8a033a0490bca0941.

//! Code-point-order and installed-table collation.

/// A loaded `LC_COLLATE` table.
///
/// The three levels are the CLDR ordering model: primary ignores letter case, secondary orders
/// lower case before upper case, and tertiary is the byte itself. `C`/`POSIX` keep unsigned byte
/// order. `from_order` reads the installed `order` line, which must list every ASCII letter in
/// primary order; bytes outside the line sort after the letters by their value, matching the
/// ASCII tail of the root collation for this bounded 0.1.0 table.
pub struct Collation {
    byte_order: bool,
    primary: [u16; 256],
    secondary: [u8; 256],
}

impl Collation {
    /// The `C`/`POSIX` unsigned byte order.
    #[must_use]
    pub const fn byte_order() -> Self {
        Self {
            byte_order: true,
            primary: [0; 256],
            secondary: [0; 256],
        }
    }

    /// Build a table from the `order` line of an installed `LC_COLLATE` file.
    ///
    /// Returns `None` unless the line lists every ASCII letter exactly once, so a truncated or
    /// foreign table is rejected rather than silently ordering nothing.
    #[must_use]
    pub fn from_order(order: &[u8]) -> Option<Self> {
        let mut lower = [false; 26];
        let mut upper = [false; 26];
        for byte in order {
            if byte.is_ascii_lowercase() {
                let slot = lower.get_mut(usize::from(byte - b'a'))?;
                if *slot {
                    return None;
                }
                *slot = true;
            } else if byte.is_ascii_uppercase() {
                let slot = upper.get_mut(usize::from(byte - b'A'))?;
                if *slot {
                    return None;
                }
                *slot = true;
            } else {
                return None;
            }
        }
        if lower.iter().any(|seen| !seen) || upper.iter().any(|seen| !seen) {
            return None;
        }
        let mut table = Self::byte_order();
        table.byte_order = false;
        for index in 0..256u16 {
            let byte = index as u8;
            let (rank, case) = if byte.is_ascii_alphabetic() {
                let letter = byte.to_ascii_lowercase() - b'a';
                (
                    u16::from(letter).saturating_add(1),
                    u8::from(byte.is_ascii_uppercase()),
                )
            } else {
                (index.saturating_add(28), 0)
            };
            if let Some(slot) = table.primary.get_mut(usize::from(byte)) {
                *slot = rank;
            }
            if let Some(slot) = table.secondary.get_mut(usize::from(byte)) {
                *slot = case;
            }
        }
        Some(table)
    }

    /// Compare two byte strings under this table.
    #[must_use]
    pub fn compare(&self, a: &[u8], b: &[u8]) -> i32 {
        if self.byte_order {
            return cmp_bytes(a, b);
        }
        let len = a.len().min(b.len());
        for index in 0..len {
            let (Some(left), Some(right)) = (a.get(index), b.get(index)) else {
                break;
            };
            let left_primary = self.primary.get(usize::from(*left)).copied().unwrap_or(0);
            let right_primary = self.primary.get(usize::from(*right)).copied().unwrap_or(0);
            if left_primary != right_primary {
                return i32::from(left_primary) - i32::from(right_primary);
            }
        }
        if a.len() != b.len() {
            return match a.len().cmp(&b.len()) {
                core::cmp::Ordering::Less => -1,
                core::cmp::Ordering::Equal => 0,
                core::cmp::Ordering::Greater => 1,
            };
        }
        for index in 0..len {
            let (Some(left), Some(right)) = (a.get(index), b.get(index)) else {
                break;
            };
            let left_secondary = self.secondary.get(usize::from(*left)).copied().unwrap_or(0);
            let right_secondary = self
                .secondary
                .get(usize::from(*right))
                .copied()
                .unwrap_or(0);
            if left_secondary != right_secondary {
                return i32::from(left_secondary) - i32::from(right_secondary);
            }
        }
        for index in 0..len {
            let (Some(left), Some(right)) = (a.get(index), b.get(index)) else {
                break;
            };
            if left != right {
                return i32::from(*left) - i32::from(*right);
            }
        }
        0
    }

    /// The transformed length `strxfrm` reports for `src`.
    #[must_use]
    pub fn xfrm_len(&self, src: &[u8]) -> usize {
        if self.byte_order {
            return src.len();
        }
        src.len().saturating_mul(6).saturating_add(3)
    }

    /// Write the transformed key. `dst` must hold [`Self::xfrm_len`] bytes.
    ///
    /// Weights use two bytes in `2..=129` and each pass ends with the separator byte `1`, so a
    /// C `strcmp` over the key compares the three levels exactly (no embedded NUL, and the
    /// separator is lower than every weight byte).
    pub fn xfrm(&self, dst: &mut [u8], src: &[u8]) {
        if self.byte_order {
            let copy = src.len().min(dst.len());
            if let (Some(out), Some(from)) = (dst.get_mut(..copy), src.get(..copy)) {
                out.copy_from_slice(from);
            }
            return;
        }
        let mut cursor = 0usize;
        for pass in 0..3u8 {
            for byte in src {
                let weight: u16 = match pass {
                    0 => self.primary.get(usize::from(*byte)).copied().unwrap_or(0),
                    1 => u16::from(self.secondary.get(usize::from(*byte)).copied().unwrap_or(0)),
                    _ => u16::from(*byte).saturating_add(1),
                };
                let high = u8::try_from((weight >> 7) & 0x7f)
                    .unwrap_or(0x7f)
                    .saturating_add(2);
                let low = u8::try_from(weight & 0x7f)
                    .unwrap_or(0x7f)
                    .saturating_add(2);
                for value in [high, low] {
                    if let Some(slot) = dst.get_mut(cursor) {
                        *slot = value;
                    }
                    cursor = cursor.saturating_add(1);
                }
            }
            if let Some(slot) = dst.get_mut(cursor) {
                *slot = 1;
            }
            cursor = cursor.saturating_add(1);
        }
    }
}

/// `strcoll`: unsigned byte order.
#[must_use]
pub fn strcoll(a: &[u8], b: &[u8]) -> i32 {
    cmp_bytes(a, b)
}

fn cmp_bytes(a: &[u8], b: &[u8]) -> i32 {
    let len = a.len().min(b.len());
    for index in 0..len {
        let (Some(left), Some(right)) = (a.get(index), b.get(index)) else {
            break;
        };
        if left != right {
            return i32::from(*left) - i32::from(*right);
        }
    }
    match a.len().cmp(&b.len()) {
        core::cmp::Ordering::Less => -1,
        core::cmp::Ordering::Equal => 0,
        core::cmp::Ordering::Greater => 1,
    }
}

/// `strxfrm`: return the source length; copy only when `dst` is longer than the source.
pub fn strxfrm(dst: Option<&mut [u8]>, src: &[u8]) -> usize {
    if let Some(dst) = dst
        && dst.len() > src.len()
        && let Some(out) = dst.get_mut(..src.len())
    {
        out.copy_from_slice(src);
    }
    src.len()
}

/// `wcscoll`: unsigned code-unit order.
#[must_use]
pub fn wcscoll(a: &[u32], b: &[u32]) -> i32 {
    let len = a.len().min(b.len());
    for index in 0..len {
        let (Some(left), Some(right)) = (a.get(index), b.get(index)) else {
            break;
        };
        if left != right {
            return if *left < *right { -1 } else { 1 };
        }
    }
    match a.len().cmp(&b.len()) {
        core::cmp::Ordering::Less => -1,
        core::cmp::Ordering::Equal => 0,
        core::cmp::Ordering::Greater => 1,
    }
}

/// `wcsxfrm`: return the source length; truncate and NUL-terminate when `dst` is non-empty.
pub fn wcsxfrm(dst: Option<&mut [u32]>, src: &[u32]) -> usize {
    if let Some(dst) = dst
        && let Some(last) = dst.len().checked_sub(1)
    {
        let copy = src.len().min(last);
        if let Some(out) = dst.get_mut(..copy)
            && let Some(from) = src.get(..copy)
        {
            out.copy_from_slice(from);
        }
        if let Some(terminator) = dst.get_mut(copy) {
            *terminator = 0;
        }
    }
    src.len()
}

#[cfg(test)]
#[path = "collate_ut.rs"]
mod tests;
