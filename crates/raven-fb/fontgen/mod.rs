// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Build-time Terminus BDF converter.
//!
//! This module is shared by `crates/raven-fb/build.rs` and the Pi 4 kernel
//! build script. It parses the selected unmodified Terminus 4.49.1 BDF files,
//! preserves every native bitmap row exactly, sorts the Unicode map once, and
//! emits compact row-aligned glyph binaries plus a small Rust metadata file
//! into `OUT_DIR`.
//!
//! No upstream build tool, Python/JavaScript script, FreeType, or GPL utility
//! is involved. The converter itself is first-party Rust; the font data it
//! transforms remains under the SIL Open Font License 1.1.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::format;
use std::fs;
use std::io;
use std::path::Path;
use std::string::String;
use std::vec::Vec;

/// One native Terminus strike selected for embedding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StrikeSpec {
    /// Identifier used in generated symbol names, e.g. `U12`.
    pub id: &'static str,
    /// Cell width in framebuffer pixels.
    pub width: u16,
    /// Cell height in framebuffer pixels.
    pub height: u16,
    /// Regular BDF filename.
    pub regular: &'static str,
    /// Bold BDF filename.
    pub bold: &'static str,
}

/// Native strikes compiled into the framebuffer console.
///
/// This is the single build-time selection list. Every other Terminus size
/// stays out of the binary; `ConsoleLayout` chooses among these strikes by
/// display geometry with no runtime configuration.
pub const STRIKES: &[StrikeSpec] = &[
    StrikeSpec {
        id: "U12",
        width: 6,
        height: 12,
        regular: "ter-u12n.bdf",
        bold: "ter-u12b.bdf",
    },
    StrikeSpec {
        id: "U16",
        width: 8,
        height: 16,
        regular: "ter-u16n.bdf",
        bold: "ter-u16b.bdf",
    },
    StrikeSpec {
        id: "U20",
        width: 10,
        height: 20,
        regular: "ter-u20n.bdf",
        bold: "ter-u20b.bdf",
    },
    StrikeSpec {
        id: "U24",
        width: 12,
        height: 24,
        regular: "ter-u24n.bdf",
        bold: "ter-u24b.bdf",
    },
    StrikeSpec {
        id: "U32",
        width: 16,
        height: 32,
        regular: "ter-u32n.bdf",
        bold: "ter-u32b.bdf",
    },
];

/// Parsed BDF face in row-aligned BDF byte order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BdfFace {
    /// Cell width in pixels.
    pub width: u16,
    /// Cell height in pixels.
    pub height: u16,
    /// Ascent in pixels.
    pub ascent: u16,
    /// Descent in pixels.
    pub descent: u16,
    /// Bytes per bitmap row (`ceil(width / 8)`).
    pub row_bytes: usize,
    /// Glyph bitmaps keyed by Unicode scalar value.
    pub glyphs: BTreeMap<u32, Vec<u8>>,
}

/// Parse one BDF text file.
///
/// Terminus uses one full-cell BBX per glyph, so each `BITMAP` row is kept as
/// the exact BDF bytes (left-aligned within `ceil(width / 8)` bytes). Any
/// malformed row, mismatched BBX, missing bitmap or duplicate encoding is
/// reported as an error instead of being guessed.
pub fn parse_bdf(text: &str) -> Result<BdfFace, String> {
    let mut width = None;
    let mut height = None;
    let mut ascent = None;
    let mut descent = None;
    let mut declared_chars = None;
    let mut glyphs = BTreeMap::new();

    let mut encoding: Option<i64> = None;
    let mut advance = None;
    let mut bbx: Option<(u16, u16)> = None;
    let mut bitmap: Option<Vec<Vec<u8>>> = None;

    for (line_number, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("FONTBOUNDINGBOX ") {
            let fields: Vec<_> = rest.split_whitespace().collect();
            if fields.len() != 4 {
                return Err(format!(
                    "line {}: malformed FONTBOUNDINGBOX",
                    line_number + 1
                ));
            }
            width = Some(parse_u16(fields[0], line_number)?);
            height = Some(parse_u16(fields[1], line_number)?);
        } else if let Some(rest) = line.strip_prefix("FONT_ASCENT ") {
            ascent = Some(parse_u16(rest.trim(), line_number)?);
        } else if let Some(rest) = line.strip_prefix("FONT_DESCENT ") {
            descent = Some(parse_u16(rest.trim(), line_number)?);
        } else if let Some(rest) = line.strip_prefix("CHARS ") {
            declared_chars = Some(parse_u16(rest.trim(), line_number)?);
        } else if line.starts_with("STARTCHAR ") {
            if encoding.is_some() || advance.is_some() || bbx.is_some() || bitmap.is_some() {
                return Err(format!("line {}: nested STARTCHAR", line_number + 1));
            }
        } else if let Some(rest) = line.strip_prefix("ENCODING ") {
            encoding = Some(
                rest.trim()
                    .parse::<i64>()
                    .map_err(|_| format!("line {}: invalid ENCODING", line_number + 1))?,
            );
        } else if let Some(rest) = line.strip_prefix("DWIDTH ") {
            let mut fields = rest.split_whitespace();
            let dx = parse_u16(fields.next().unwrap_or_default(), line_number)?;
            if advance.replace(dx).is_some()
                || fields.next() != Some("0")
                || fields.next().is_some()
            {
                return Err(format!(
                    "line {}: invalid horizontal DWIDTH",
                    line_number + 1
                ));
            }
        } else if let Some(rest) = line.strip_prefix("BBX ") {
            let fields: Vec<_> = rest.split_whitespace().collect();
            if fields.len() != 4 {
                return Err(format!("line {}: malformed BBX", line_number + 1));
            }
            let glyph_width = parse_u16(fields[0], line_number)?;
            let glyph_height = parse_u16(fields[1], line_number)?;
            let x_offset = fields[2]
                .parse::<i32>()
                .map_err(|_| format!("line {}: invalid BBX x offset", line_number + 1))?;
            let _y_offset = fields[3]
                .parse::<i32>()
                .map_err(|_| format!("line {}: invalid BBX y offset", line_number + 1))?;
            if x_offset != 0 {
                return Err(format!(
                    "line {}: non-zero BBX x offset is not supported",
                    line_number + 1
                ));
            }
            bbx = Some((glyph_width, glyph_height));
        } else if line == "BITMAP" {
            bitmap = Some(Vec::new());
        } else if line == "ENDCHAR" {
            let (font_width, font_height) = (
                width.ok_or("glyph before FONTBOUNDINGBOX")?,
                height.ok_or("glyph before FONTBOUNDINGBOX")?,
            );
            let code =
                encoding.ok_or_else(|| format!("line {}: missing ENCODING", line_number + 1))?;
            let (glyph_width, glyph_height) =
                bbx.ok_or_else(|| format!("line {}: missing BBX", line_number + 1))?;
            // The console uses fixed cells. Device advance must equal the
            // full bitmap width, independent of ink coverage or byte padding.
            if advance.take() != Some(font_width) {
                return Err(format!(
                    "line {}: expected DWIDTH {font_width} 0",
                    line_number + 1
                ));
            }
            if glyph_width != font_width || glyph_height != font_height {
                return Err(format!(
                    "line {}: BBX {glyph_width}x{glyph_height} differs from font {font_width}x{font_height}",
                    line_number + 1
                ));
            }
            let rows = bitmap.ok_or_else(|| format!("line {}: missing BITMAP", line_number + 1))?;
            let row_bytes = usize::from(font_width).div_ceil(8);
            if rows.len() != usize::from(font_height) {
                return Err(format!(
                    "line {}: bitmap has {} rows, expected {font_height}",
                    line_number + 1,
                    rows.len()
                ));
            }
            let mut data = Vec::with_capacity(row_bytes * usize::from(font_height));
            for row in rows {
                if row.len() != row_bytes {
                    return Err(format!(
                        "line {}: bitmap row has {} bytes, expected {row_bytes}",
                        line_number + 1,
                        row.len()
                    ));
                }
                data.extend_from_slice(&row);
            }
            if code >= 0 {
                let code = u32::try_from(code).map_err(|_| {
                    format!(
                        "line {}: encoding {code} is outside Unicode",
                        line_number + 1
                    )
                })?;
                if glyphs.insert(code, data).is_some() {
                    return Err(format!(
                        "line {}: duplicate ENCODING {code}",
                        line_number + 1
                    ));
                }
            }
            encoding = None;
            bbx = None;
            bitmap = None;
        } else if let Some(rows) = bitmap.as_mut() {
            if line.is_empty() || !line.len().is_multiple_of(2) {
                return Err(format!("line {}: malformed bitmap row", line_number + 1));
            }
            let mut bytes = Vec::with_capacity(line.len() / 2);
            for pair in line.as_bytes().chunks_exact(2) {
                let pair = std::str::from_utf8(pair)
                    .map_err(|_| format!("line {}: non-ASCII bitmap row", line_number + 1))?;
                let byte = u8::from_str_radix(pair, 16)
                    .map_err(|_| format!("line {}: invalid hex bitmap row", line_number + 1))?;
                bytes.push(byte);
            }
            rows.push(bytes);
        }
    }

    if encoding.is_some() || advance.is_some() || bbx.is_some() || bitmap.is_some() {
        return Err(String::from("unterminated glyph at end of BDF"));
    }
    let width = width.ok_or("missing FONTBOUNDINGBOX width")?;
    let height = height.ok_or("missing FONTBOUNDINGBOX height")?;
    let ascent = ascent.ok_or("missing FONT_ASCENT")?;
    let descent = descent.ok_or("missing FONT_DESCENT")?;
    let declared_chars = declared_chars.ok_or("missing CHARS")?;
    if usize::from(declared_chars) != glyphs.len() {
        return Err(format!(
            "CHARS declares {declared_chars} glyphs, parsed {}",
            glyphs.len()
        ));
    }
    Ok(BdfFace {
        width,
        height,
        ascent,
        descent,
        row_bytes: usize::from(width).div_ceil(8),
        glyphs,
    })
}

fn parse_u16(text: &str, line_number: usize) -> Result<u16, String> {
    text.parse::<u16>().map_err(|_| {
        format!(
            "line {}: invalid unsigned integer `{text}`",
            line_number + 1
        )
    })
}

/// Read and parse one BDF file.
pub fn read_bdf(path: &Path) -> Result<BdfFace, String> {
    let text = fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
    parse_bdf(&text).map_err(|error| format!("{}: {error}", path.display()))
}

/// Generate `terminus_tables.rs` and the glyph binaries in `out_dir`.
///
/// `font_dir` is the vendored `crates/raven-fb/terminus` directory. The BDF
/// files live under `bdf/`. Every selected face must have identical Unicode
/// coverage; the shared sorted lookup table is emitted only once.
pub fn generate(font_dir: &Path, out_dir: &Path) -> io::Result<()> {
    let bdf_dir = font_dir.join("bdf");
    let mut parsed: Vec<(StrikeSpec, BdfFace, BdfFace)> = Vec::new();
    for &spec in STRIKES {
        let regular_path = bdf_dir.join(spec.regular);
        let bold_path = bdf_dir.join(spec.bold);
        let regular = convert_face(&regular_path, spec).map_err(io::Error::other)?;
        let bold = convert_face(&bold_path, spec).map_err(io::Error::other)?;
        let regular_keys: Vec<_> = regular.glyphs.keys().copied().collect();
        let bold_keys: Vec<_> = bold.glyphs.keys().copied().collect();
        if regular_keys != bold_keys {
            return Err(io::Error::other(format!(
                "{} and {} have different Unicode coverage",
                spec.regular, spec.bold
            )));
        }
        parsed.push((spec, regular, bold));
    }

    let codepoints: Vec<u32> = parsed
        .first()
        .map(|(_, regular, _)| regular.glyphs.keys().copied().collect())
        .unwrap_or_default();
    for (spec, regular, _) in &parsed {
        let keys: Vec<_> = regular.glyphs.keys().copied().collect();
        if keys != codepoints {
            return Err(io::Error::other(format!(
                "{} Unicode coverage differs from {}",
                spec.regular, parsed[0].0.regular
            )));
        }
    }

    fs::create_dir_all(out_dir)?;
    for (spec, regular, bold) in &parsed {
        write_face_bin(
            out_dir,
            &spec.id.to_ascii_lowercase(),
            'n',
            regular,
            &codepoints,
        )?;
        write_face_bin(
            out_dir,
            &spec.id.to_ascii_lowercase(),
            'b',
            bold,
            &codepoints,
        )?;
    }

    let mut output = String::new();
    output.push_str("// SPDX-License-Identifier: OFL-1.1\n");
    output.push_str("// Copyright (C) 2020 Dimitar Toshkov Zhekov, with Reserved Font Name \"Terminus Font\".\n");
    output.push_str("// Generated by crates/raven-fb/fontgen/mod.rs from unmodified Terminus 4.49.1 BDF sources.\n");
    output.push_str(
        "// This derivative bitmap data is distributed under the SIL Open Font License 1.1.\n\n",
    );
    output.push_str("pub(crate) const TERMINUS_CODEPOINTS: &[u32] = &[\n");
    for chunk in codepoints.chunks(12) {
        output.push_str("    ");
        for code in chunk {
            let _ = write!(output, "0x{code:04x}, ");
        }
        output.push('\n');
    }
    output.push_str("];\n\n");

    for (spec, regular, bold) in &parsed {
        let lower = spec.id.to_ascii_lowercase();
        let (ascent, descent) = (regular.ascent, regular.descent);
        if bold.ascent != ascent || bold.descent != descent {
            return Err(io::Error::other(format!(
                "{} regular/bold vertical metrics differ",
                spec.regular
            )));
        }
        let row_bytes = regular.row_bytes;
        let glyph_bytes = row_bytes * usize::from(regular.height);
        let _ = write!(
            output,
            "pub(crate) static TERMINUS_{id}N_GLYPHS: &[u8] = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/terminus_{lower}n.bin\"));\n\
             pub(crate) static FONT_{id}N: super::BitmapFont = super::BitmapFont {{\n\
             \x20   width: {width}, height: {height}, ascent: {ascent}, descent: {descent},\n\
             \x20   row_bytes: {row_bytes}, glyph_bytes: {glyph_bytes},\n\
             \x20   codepoints: TERMINUS_CODEPOINTS, glyphs: TERMINUS_{id}N_GLYPHS,\n\
             }};\n",
            id = spec.id,
            lower = lower,
            width = regular.width,
            height = regular.height,
            ascent = ascent,
            descent = descent,
            row_bytes = row_bytes,
            glyph_bytes = glyph_bytes,
        );
        let _ = write!(
            output,
            "pub(crate) static TERMINUS_{id}B_GLYPHS: &[u8] = include_bytes!(concat!(env!(\"OUT_DIR\"), \"/terminus_{lower}b.bin\"));\n\
             pub(crate) static FONT_{id}B: super::BitmapFont = super::BitmapFont {{\n\
             \x20   width: {width}, height: {height}, ascent: {ascent}, descent: {descent},\n\
             \x20   row_bytes: {row_bytes}, glyph_bytes: {glyph_bytes},\n\
             \x20   codepoints: TERMINUS_CODEPOINTS, glyphs: TERMINUS_{id}B_GLYPHS,\n\
             }};\n\n",
            id = spec.id,
            lower = lower,
            width = bold.width,
            height = bold.height,
            ascent = ascent,
            descent = descent,
            row_bytes = row_bytes,
            glyph_bytes = glyph_bytes,
        );
    }

    let _ = writeln!(
        output,
        "pub(crate) static FONTS: [super::ConsoleFont; {}] = [",
        parsed.len()
    );
    for (spec, _, _) in &parsed {
        let _ = writeln!(
            output,
            "    super::ConsoleFont {{ regular: &FONT_{id}N, bold: &FONT_{id}B }},",
            id = spec.id
        );
    }
    output.push_str("];\n");

    fs::write(out_dir.join("terminus_tables.rs"), output)?;
    Ok(())
}

fn convert_face(path: &Path, spec: StrikeSpec) -> Result<BdfFace, String> {
    let face = read_bdf(path)?;
    if face.width != spec.width || face.height != spec.height {
        return Err(format!(
            "{} is {}x{}, expected {}x{}",
            path.display(),
            face.width,
            face.height,
            spec.width,
            spec.height
        ));
    }
    Ok(face)
}

fn write_face_bin(
    out_dir: &Path,
    stem: &str,
    weight: char,
    face: &BdfFace,
    codepoints: &[u32],
) -> io::Result<()> {
    let capacity = codepoints
        .len()
        .saturating_mul(face.row_bytes)
        .saturating_mul(usize::from(face.height));
    let mut bytes = Vec::with_capacity(capacity);
    for code in codepoints {
        let glyph = face
            .glyphs
            .get(code)
            .ok_or_else(|| io::Error::other(format!("missing U+{code:04X} in {} face", stem)))?;
        bytes.extend_from_slice(glyph);
    }
    fs::write(out_dir.join(format!("terminus_{stem}{weight}.bin")), bytes)
}

/// Paths whose changes must invalidate a build script run.
#[allow(dead_code)]
pub fn source_paths(font_dir: &Path) -> Vec<std::path::PathBuf> {
    let bdf_dir = font_dir.join("bdf");
    let mut paths = Vec::new();
    for strike in STRIKES {
        paths.push(bdf_dir.join(strike.regular));
        paths.push(bdf_dir.join(strike.bold));
    }
    paths
}

#[cfg(test)]
#[path = "fontgen_ut.rs"]
mod tests;
