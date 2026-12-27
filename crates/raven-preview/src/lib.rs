// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Lossless RGB PNG writer and nearest-neighbour crop helpers for host previews.
//!
//! This crate is a host-side artifact tool only. It writes the exact pixels produced by
//! `raven-fb` without resampling; enlarged previews are integer nearest-neighbour crops of
//! the same unscaled framebuffer image.

use flate2::Compression;
use flate2::write::ZlibEncoder;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;

/// An 8-bit RGB image with tightly packed rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RgbImage {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

impl RgbImage {
    /// Create an all-black image.
    #[must_use]
    pub fn black(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pixels: vec![0; width as usize * height as usize * 3],
        }
    }

    /// Convert a 32-bit little-endian RGB0 scanout buffer into an RGB image.
    pub fn from_rgb888(pixels: &[u8], width: u32, height: u32, pitch: u32) -> Result<Self, String> {
        let stride = usize::try_from(pitch).map_err(|_| "pitch overflow".to_string())?;
        let width_usize = usize::try_from(width).map_err(|_| "width overflow".to_string())?;
        let height_usize = usize::try_from(height).map_err(|_| "height overflow".to_string())?;
        if stride < width_usize.saturating_mul(4)
            || stride
                .checked_mul(height_usize)
                .is_none_or(|bytes| bytes > pixels.len())
        {
            return Err("scanout buffer is smaller than geometry".to_string());
        }
        let mut rgb = Vec::with_capacity(
            width_usize
                .checked_mul(height_usize)
                .and_then(|pixels| pixels.checked_mul(3))
                .ok_or_else(|| "image size overflow".to_string())?,
        );
        for row in 0..height_usize {
            let line = &pixels[row * stride..row * stride + width_usize * 4];
            for pixel in line.chunks_exact(4) {
                rgb.extend_from_slice(&pixel[..3]);
            }
        }
        Ok(Self {
            width,
            height,
            pixels: rgb,
        })
    }

    /// Image width in pixels.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Image height in pixels.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Tightly packed RGB bytes.
    #[must_use]
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Return an exact crop `(x, y, width, height)`.
    pub fn crop(&self, x: u32, y: u32, width: u32, height: u32) -> Result<Self, String> {
        let x_end = x
            .checked_add(width)
            .ok_or_else(|| "crop x overflow".to_string())?;
        let y_end = y
            .checked_add(height)
            .ok_or_else(|| "crop y overflow".to_string())?;
        if width == 0 || height == 0 || x_end > self.width || y_end > self.height {
            return Err("crop is outside the image".to_string());
        }
        let mut pixels = Vec::with_capacity(width as usize * height as usize * 3);
        for row in y..y_end {
            let start = (row as usize * self.width as usize + x as usize) * 3;
            let end = start + width as usize * 3;
            pixels.extend_from_slice(&self.pixels[start..end]);
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    /// Enlarge by exact integer pixel replication (nearest neighbour).
    pub fn nearest_neighbour(&self, scale: u32) -> Result<Self, String> {
        if scale == 0 {
            return Err("scale must be non-zero".to_string());
        }
        if scale == 1 {
            return Ok(self.clone());
        }
        let width = self
            .width
            .checked_mul(scale)
            .ok_or_else(|| "scaled width overflow".to_string())?;
        let height = self
            .height
            .checked_mul(scale)
            .ok_or_else(|| "scaled height overflow".to_string())?;
        let mut pixels = Vec::with_capacity(width as usize * height as usize * 3);
        for row in 0..self.height {
            let source_start = row as usize * self.width as usize * 3;
            let source = &self.pixels[source_start..source_start + self.width as usize * 3];
            let mut expanded_row = Vec::with_capacity(width as usize * 3);
            for pixel in source.chunks_exact(3) {
                for _ in 0..scale {
                    expanded_row.extend_from_slice(pixel);
                }
            }
            for _ in 0..scale {
                pixels.extend_from_slice(&expanded_row);
            }
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    /// Write a lossless RGB PNG at `path`.
    pub fn write_png(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut filtered = Vec::with_capacity((self.width as usize * 3 + 1) * self.height as usize);
        for row in self.pixels.chunks_exact(self.width as usize * 3) {
            filtered.push(0); // PNG filter type None
            filtered.extend_from_slice(row);
        }
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
        encoder.write_all(&filtered)?;
        let idat = encoder.finish()?;

        let mut file = BufWriter::new(File::create(path)?);
        file.write_all(b"\x89PNG\r\n\x1a\n")?;
        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&self.width.to_be_bytes());
        ihdr.extend_from_slice(&self.height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        write_chunk(&mut file, b"IHDR", &ihdr)?;
        write_chunk(&mut file, b"IDAT", &idat)?;
        write_chunk(&mut file, b"IEND", &[])?;
        file.flush()
    }

    /// Write an unscaled PNG and a nearest-neighbour crop as separate files.
    pub fn write_png_and_crop(
        &self,
        unscaled: &Path,
        crop: (u32, u32, u32, u32),
        scale: u32,
        enlarged: &Path,
    ) -> Result<(), String> {
        self.write_png(unscaled)
            .map_err(|error| format!("{}: {error}", unscaled.display()))?;
        let cropped = self.crop(crop.0, crop.1, crop.2, crop.3)?;
        let enlarged_image = cropped.nearest_neighbour(scale)?;
        enlarged_image
            .write_png(enlarged)
            .map_err(|error| format!("{}: {error}", enlarged.display()))
    }
}

fn write_chunk(writer: &mut impl Write, kind: &[u8; 4], data: &[u8]) -> io::Result<()> {
    let length = u32::try_from(data.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "PNG chunk too large"))?;
    writer.write_all(&length.to_be_bytes())?;
    writer.write_all(kind)?;
    writer.write_all(data)?;
    let mut crc = Crc32::new();
    crc.update(kind);
    crc.update(data);
    writer.write_all(&crc.finish().to_be_bytes())
}

struct Crc32 {
    value: u32,
}

impl Crc32 {
    const fn new() -> Self {
        Self { value: 0xffff_ffff }
    }

    fn update(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.value ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (self.value & 1).wrapping_neg();
                self.value = (self.value >> 1) ^ (0xedb8_8320 & mask);
            }
        }
    }

    const fn finish(self) -> u32 {
        !self.value
    }
}

#[cfg(test)]
#[path = "preview_ut.rs"]
mod tests;
