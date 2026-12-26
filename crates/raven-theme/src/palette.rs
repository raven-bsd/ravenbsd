// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! The semantic roles and the built-in palettes.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// One semantic role. A role is a meaning, never a colour name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Role {
    /// Primary emphasis.
    Accent,
    /// Secondary/de-emphasised text.
    Muted,
    /// Borders and separators.
    Border,
    /// A successful result.
    Success,
    /// A warning.
    Warning,
    /// An error.
    Error,
    /// Informational text.
    Info,
    /// A filesystem path.
    Path,
    /// A numeric value.
    Number,
    /// A string literal.
    String,
    /// A keyword.
    Keyword,
}

impl Role {
    /// Every role, in display order.
    pub const ALL: [Self; 11] = [
        Self::Accent,
        Self::Muted,
        Self::Border,
        Self::Success,
        Self::Warning,
        Self::Error,
        Self::Info,
        Self::Path,
        Self::Number,
        Self::String,
        Self::Keyword,
    ];

    /// The stable role name used by JSON and TOML.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Accent => "accent",
            Self::Muted => "muted",
            Self::Border => "border",
            Self::Success => "success",
            Self::Warning => "warning",
            Self::Error => "error",
            Self::Info => "info",
            Self::Path => "path",
            Self::Number => "number",
            Self::String => "string",
            Self::Keyword => "keyword",
        }
    }

    /// Parse a role name.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|role| role.as_str() == name)
    }

    /// The role's index in a palette array.
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::Accent => 0,
            Self::Muted => 1,
            Self::Border => 2,
            Self::Success => 3,
            Self::Warning => 4,
            Self::Error => 5,
            Self::Info => 6,
            Self::Path => 7,
            Self::Number => 8,
            Self::String => 9,
            Self::Keyword => 10,
        }
    }
}

/// One 24-bit sRGB colour.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Rgb {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
}

impl Rgb {
    /// Construct a colour.
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Parse six hex digits, with or without a leading `#`.
    #[must_use]
    pub fn parse_hex(text: &str) -> Option<Self> {
        let digits = text.strip_prefix('#').unwrap_or(text);
        if digits.len() != 6 || !digits.is_ascii() {
            return None;
        }
        let value = u32::from_str_radix(digits, 16).ok()?;
        Some(Self::new(
            u8::try_from(value >> 16).ok()?,
            u8::try_from((value >> 8) & 0xff).ok()?,
            u8::try_from(value & 0xff).ok()?,
        ))
    }

    /// The lowercase `#rrggbb` spelling.
    #[must_use]
    pub fn to_hex(self) -> String {
        let mut out = String::with_capacity(7);
        out.push('#');
        for byte in [self.r, self.g, self.b] {
            out.push(hex_digit(byte >> 4));
            out.push(hex_digit(byte & 0xf));
        }
        out
    }

    /// WCAG relative luminance.
    #[must_use]
    pub fn luminance(self) -> f32 {
        fn channel(value: u8) -> f32 {
            // A monotonic gamma-2 approximation; the exact WCAG curve needs `libm`, which the
            // no_std core does not carry.
            let value = f32::from(value) / 255.0;
            value * value
        }
        0.2126 * channel(self.r) + 0.7152 * channel(self.g) + 0.0722 * channel(self.b)
    }

    /// WCAG contrast ratio against `other`.
    #[must_use]
    pub fn contrast(self, other: Self) -> f32 {
        let first = self.luminance();
        let second = other.luminance();
        let (high, low) = if first > second {
            (first, second)
        } else {
            (second, first)
        };
        (high + 0.05) / (low + 0.05)
    }
}

fn hex_digit(value: u8) -> char {
    match value {
        0..=9 => char::from(b'0' + value),
        _ => char::from(b'a' + (value - 10)),
    }
}

/// One palette: a name, a background and one colour per role.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Palette {
    /// Palette name.
    pub name: String,
    /// Background colour used for contrast validation.
    pub background: Rgb,
    roles: [Rgb; 11],
}

impl Palette {
    /// The default RavenBSD palette inferred one-to-one from rtop's UI palette.
    #[must_use]
    pub fn ravenbsd() -> Self {
        Self {
            name: "ravenbsd".to_string(),
            background: Rgb::new(0x26, 0x26, 0x26), // xterm 235
            roles: [
                Rgb::new(0xff, 0x00, 0xd7), // accent  = xterm 200
                Rgb::new(0x80, 0x80, 0x80), // muted   = xterm 244
                Rgb::new(0x4e, 0x4e, 0x4e), // border  = xterm 239
                Rgb::new(0x00, 0xff, 0xaf), // success = xterm 49
                Rgb::new(0xd7, 0xaf, 0x00), // warning = xterm 178
                Rgb::new(0xff, 0x00, 0x87), // error   = xterm 198
                Rgb::new(0xd7, 0xff, 0xaf), // info    = xterm 193
                Rgb::new(0xda, 0xda, 0xda), // path    = xterm 253
                Rgb::new(0xd7, 0xaf, 0x00), // number  = warning
                Rgb::new(0x00, 0xff, 0xaf), // string  = success
                Rgb::new(0xaf, 0x5f, 0xaf), // keyword = xterm 133
            ],
        }
    }

    /// The Raven Violet palette from the original architectural theme table.
    ///
    /// The nine named colours are the `raven-violet` table in
    /// `architecture/19-modern-tools-and-theme.md` section 3.1. The extra semantic roles are
    /// projected onto it: `path` uses the foreground, `number` the warning orange, `string` the
    /// success green and `keyword` the alternate accent.
    #[must_use]
    pub fn raven_violet() -> Self {
        Self {
            name: "raven-violet".to_string(),
            background: Rgb::new(0x28, 0x2a, 0x36),
            roles: [
                Rgb::new(0xb3, 0x88, 0xff), // accent
                Rgb::new(0x62, 0x72, 0xa4), // muted
                Rgb::new(0x44, 0x47, 0x5a), // border
                Rgb::new(0x50, 0xfa, 0x7b), // success
                Rgb::new(0xff, 0xb8, 0x6c), // warning
                Rgb::new(0xff, 0x55, 0x55), // error
                Rgb::new(0x8b, 0xe9, 0xfd), // info
                Rgb::new(0xf8, 0xf8, 0xf2), // path = foreground
                Rgb::new(0xff, 0xb8, 0x6c), // number = warning
                Rgb::new(0x50, 0xfa, 0x7b), // string = success
                Rgb::new(0xff, 0x79, 0xc6), // keyword = accent_alt
            ],
        }
    }

    /// The monochrome palette with a deliberate multi-level grey scale.
    #[must_use]
    pub fn mono() -> Self {
        Self {
            name: "mono".to_string(),
            background: Rgb::new(0x0d, 0x0d, 0x0d),
            roles: [
                Rgb::new(0xe8, 0xe8, 0xe8), // accent
                Rgb::new(0x8a, 0x8a, 0x8a), // muted
                Rgb::new(0x33, 0x33, 0x33), // border
                Rgb::new(0xc2, 0xc2, 0xc2), // success
                Rgb::new(0xae, 0xae, 0xae), // warning
                Rgb::new(0xf8, 0xf8, 0xf8), // error
                Rgb::new(0x96, 0x96, 0x96), // info
                Rgb::new(0xde, 0xde, 0xde), // path
                Rgb::new(0xb8, 0xb8, 0xb8), // number
                Rgb::new(0xd0, 0xd0, 0xd0), // string
                Rgb::new(0xf0, 0xf0, 0xf0), // keyword
            ],
        }
    }

    /// Dracula: red highlight gradations over a full greyscale base.
    #[must_use]
    pub fn dracula() -> Self {
        let grey = |level: u8| Rgb::new(level, level, level);
        Self {
            name: "dracula".to_string(),
            background: grey(0x0f),
            roles: [
                Rgb::new(0xe6, 0x39, 0x46), // accent  = bright red
                grey(0x8c),                 // muted
                grey(0x3a),                 // border
                Rgb::new(0xd0, 0xff, 0xd0), // success = bright white, greenish
                grey(0x94),                 // warning
                Rgb::new(0xff, 0x4d, 0x5a), // error   = bright red
                grey(0xc8),                 // info
                grey(0xe0),                 // path
                grey(0xa8),                 // number
                grey(0xc0),                 // string
                Rgb::new(0xff, 0x6b, 0x6b), // keyword = light red
            ],
        }
    }

    /// Nord.
    #[must_use]
    pub fn nord() -> Self {
        Self {
            name: "nord".to_string(),
            background: Rgb::new(0x2e, 0x34, 0x40),
            roles: [
                Rgb::new(0x88, 0xc0, 0xd0),
                Rgb::new(0x87, 0x92, 0xa6),
                Rgb::new(0x3b, 0x42, 0x52),
                Rgb::new(0xa3, 0xbe, 0x8c),
                Rgb::new(0xeb, 0xcb, 0x8b),
                Rgb::new(0xbf, 0x61, 0x6a),
                Rgb::new(0x81, 0xa1, 0xc1),
                Rgb::new(0xec, 0xef, 0xf4),
                Rgb::new(0xeb, 0xcb, 0x8b),
                Rgb::new(0xa3, 0xbe, 0x8c),
                Rgb::new(0xb4, 0x8e, 0xad),
            ],
        }
    }

    /// Gruvbox Dark.
    #[must_use]
    pub fn gruvbox_dark() -> Self {
        Self {
            name: "gruvbox-dark".to_string(),
            background: Rgb::new(0x28, 0x28, 0x28),
            roles: [
                Rgb::new(0xfe, 0x80, 0x19),
                Rgb::new(0xa8, 0x99, 0x84),
                Rgb::new(0x3c, 0x38, 0x36),
                Rgb::new(0xb8, 0xbb, 0x26),
                Rgb::new(0xfa, 0xbd, 0x2f),
                Rgb::new(0xfb, 0x49, 0x34),
                Rgb::new(0x83, 0xa5, 0x98),
                Rgb::new(0xeb, 0xdb, 0xb2),
                Rgb::new(0xd7, 0x99, 0x21),
                Rgb::new(0xb8, 0xbb, 0x26),
                Rgb::new(0xd3, 0x86, 0x9b),
            ],
        }
    }

    /// Solarized Dark.
    #[must_use]
    pub fn solarized_dark() -> Self {
        Self {
            name: "solarized-dark".to_string(),
            background: Rgb::new(0x00, 0x2b, 0x36),
            roles: [
                Rgb::new(0x26, 0x8b, 0xd2),
                Rgb::new(0x93, 0xa1, 0xa1),
                Rgb::new(0x07, 0x36, 0x42),
                Rgb::new(0x85, 0x99, 0x00),
                Rgb::new(0xb5, 0x89, 0x00),
                Rgb::new(0xdc, 0x32, 0x2f),
                Rgb::new(0x2a, 0xa1, 0x98),
                Rgb::new(0xee, 0xe8, 0xd5),
                Rgb::new(0xcb, 0x4b, 0x16),
                Rgb::new(0x85, 0x99, 0x00),
                Rgb::new(0xd3, 0x36, 0x82),
            ],
        }
    }

    /// One Dark.
    #[must_use]
    pub fn one_dark() -> Self {
        Self {
            name: "one-dark".to_string(),
            background: Rgb::new(0x28, 0x2c, 0x34),
            roles: [
                Rgb::new(0x61, 0xaf, 0xef),
                Rgb::new(0x8b, 0x92, 0xa0),
                Rgb::new(0x3e, 0x44, 0x51),
                Rgb::new(0x98, 0xc3, 0x79),
                Rgb::new(0xe5, 0xc0, 0x7b),
                Rgb::new(0xe0, 0x6c, 0x75),
                Rgb::new(0x56, 0xb6, 0xc2),
                Rgb::new(0xab, 0xb2, 0xbf),
                Rgb::new(0xd1, 0x9a, 0x66),
                Rgb::new(0x98, 0xc3, 0x79),
                Rgb::new(0xc6, 0x78, 0xdd),
            ],
        }
    }

    /// Tokyo Night.
    #[must_use]
    pub fn tokyo_night() -> Self {
        Self {
            name: "tokyo-night".to_string(),
            background: Rgb::new(0x1a, 0x1b, 0x26),
            roles: [
                Rgb::new(0x7a, 0xa2, 0xf7),
                Rgb::new(0x7f, 0x8b, 0xb3),
                Rgb::new(0x3b, 0x42, 0x61),
                Rgb::new(0x9e, 0xce, 0x6a),
                Rgb::new(0xe0, 0xaf, 0x68),
                Rgb::new(0xf7, 0x76, 0x8e),
                Rgb::new(0x7d, 0xcf, 0xff),
                Rgb::new(0xc0, 0xca, 0xf5),
                Rgb::new(0xff, 0x9e, 0x64),
                Rgb::new(0x9e, 0xce, 0x6a),
                Rgb::new(0xbb, 0x9a, 0xf7),
            ],
        }
    }

    /// The classic 16-colour-inspired palette.
    #[must_use]
    pub fn classic() -> Self {
        Self {
            name: "classic".to_string(),
            background: Rgb::new(0, 0, 0),
            roles: [
                Rgb::new(0x55, 0x55, 0xff),
                Rgb::new(0xaa, 0xaa, 0xaa),
                Rgb::new(0x55, 0x55, 0x55),
                Rgb::new(0x55, 0xff, 0x55),
                Rgb::new(0xff, 0xff, 0x55),
                Rgb::new(0xff, 0x55, 0x55),
                Rgb::new(0x55, 0xff, 0xff),
                Rgb::new(0x55, 0xaa, 0xff),
                Rgb::new(0xff, 0xaa, 0x55),
                Rgb::new(0xaa, 0xff, 0xaa),
                Rgb::new(0xff, 0x55, 0xff),
            ],
        }
    }

    /// Names of the built-in palettes in appearance-menu order.
    #[must_use]
    pub const fn builtin_names() -> &'static [&'static str] {
        &[
            "ravenbsd",
            "mono",
            "classic",
            "raven-violet",
            "dracula",
            "nord",
            "gruvbox-dark",
            "solarized-dark",
            "one-dark",
            "tokyo-night",
        ]
    }

    /// A palette by built-in name.
    #[must_use]
    pub fn builtin(name: &str) -> Option<Self> {
        match name {
            "ravenbsd" => Some(Self::ravenbsd()),
            "raven-violet" => Some(Self::raven_violet()),
            "mono" => Some(Self::mono()),
            "classic" => Some(Self::classic()),
            "dracula" => Some(Self::dracula()),
            "nord" => Some(Self::nord()),
            "gruvbox-dark" => Some(Self::gruvbox_dark()),
            "solarized-dark" => Some(Self::solarized_dark()),
            "one-dark" => Some(Self::one_dark()),
            "tokyo-night" => Some(Self::tokyo_night()),
            _ => None,
        }
    }

    /// The colour of one role.
    #[must_use]
    pub fn get(&self, role: Role) -> Rgb {
        self.roles[role.index()]
    }

    /// Replace one role.
    pub fn set(&mut self, role: Role, colour: Rgb) {
        self.roles[role.index()] = colour;
    }

    /// The roles in display order.
    #[must_use]
    pub fn roles(&self) -> Vec<(Role, Rgb)> {
        Role::ALL
            .into_iter()
            .map(|role| (role, self.get(role)))
            .collect()
    }

    /// The compact environment spelling: 11 `#rrggbb` values in [`Role::ALL`] order.
    #[must_use]
    pub fn to_env_spec(&self) -> String {
        let mut spec = String::new();
        for role in Role::ALL {
            if !spec.is_empty() {
                spec.push(':');
            }
            spec.push_str(&self.get(role).to_hex());
        }
        spec
    }

    /// Parse the compact environment spelling.
    ///
    /// Exactly 11 non-empty values are required; each value is six hex digits with an optional
    /// leading `#`. A wrong count or any invalid value returns `None`.
    #[must_use]
    pub fn from_env_spec(spec: &str) -> Option<Self> {
        let mut parts = spec.split(':');
        let mut palette = Self::default();
        for role in Role::ALL {
            let value = parts.next()?;
            if value.is_empty() {
                return None;
            }
            palette.set(role, Rgb::parse_hex(value)?);
        }
        if parts.next().is_some() {
            return None;
        }
        Some(palette)
    }

    /// Read `RAVEN_PALETTE` on a std build.
    ///
    /// A no_std caller has no process-environment API; it passes the value to
    /// [`Palette::from_env_spec`] instead. Invalid or absent values return `None` silently.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        #[cfg(feature = "std")]
        {
            let spec = std::env::var("RAVEN_PALETTE").ok()?;
            Self::from_env_spec(&spec)
        }
        #[cfg(not(feature = "std"))]
        {
            None
        }
    }

    /// The runtime palette: `RAVEN_PALETTE` on a std build, else the compiled default.
    ///
    /// no_std callers use [`Palette::from_env_spec`] with the value obtained from their argument
    /// view and fall back to this method's default.
    #[must_use]
    pub fn current() -> Self {
        #[cfg(feature = "std")]
        {
            Self::from_env().unwrap_or_default()
        }
        #[cfg(not(feature = "std"))]
        {
            Self::default()
        }
    }
}

impl Default for Palette {
    fn default() -> Self {
        Self::ravenbsd()
    }
}

#[cfg(test)]
#[path = "palette_ut.rs"]
mod tests;
