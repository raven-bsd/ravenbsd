// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Relocation of prepared module sections before executable mappings are published.

use alloc::vec::Vec;
use core::ops::Range;
use raven_elf::{
    ElfError, Machine,
    inspect::{Rela, SHN_ABS, SHN_UNDEF, SHT_RELA, STB_GLOBAL, STB_WEAK, Symbol},
};

use crate::{Image, PERMISSIONS, Permission, Placement};

const SHT_REL: u32 = 9;
const R_X86_64_64: u32 = 1;
const R_X86_64_PC32: u32 = 2;
const R_X86_64_PLT32: u32 = 4;
const R_X86_64_32: u32 = 10;
const R_X86_64_32S: u32 = 11;
const R_AARCH64_ABS64: u32 = 257;
const R_AARCH64_ADR_PREL_PG_HI21: u32 = 275;
const R_AARCH64_ADD_ABS_LO12_NC: u32 = 277;
const R_AARCH64_LDST8_ABS_LO12_NC: u32 = 278;
const R_AARCH64_JUMP26: u32 = 282;
const R_AARCH64_CALL26: u32 = 283;
const R_AARCH64_LDST16_ABS_LO12_NC: u32 = 284;
const R_AARCH64_LDST32_ABS_LO12_NC: u32 = 285;
const R_AARCH64_LDST64_ABS_LO12_NC: u32 = 286;
const R_AARCH64_LDST128_ABS_LO12_NC: u32 = 299;

/// One region's writable staging buffer and the address at which it will execute or be accessed.
pub struct Mapping<'a> {
    /// Final virtual address, which may differ from the staging buffer's address.
    pub address: u64,
    /// Writable staging buffer of exactly the planned size.
    pub bytes: &'a mut [u8],
}

/// The three independently mapped permission classes.
pub struct Mappings<'a> {
    /// Constant data.
    pub rodata: Mapping<'a>,
    /// Mutable data.
    pub data: Mapping<'a>,
    /// Machine instructions.
    pub text: Mapping<'a>,
}

/// Why an object could not be linked.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinkError {
    /// The relocation or symbol table is invalid.
    Elf(ElfError),
    /// A staging mapping does not fit the layout, is misaligned, or overlaps another mapping.
    InvalidMapping,
    /// Implicit addend relocations are not supported in loadable sections.
    ImplicitAddend,
    /// The architecture-specific relocation is unsupported.
    UnsupportedRelocation(u32),
    /// The relocation's write extends beyond its target section.
    TargetRange,
    /// The referenced symbol is malformed or is defined in a section that is not mapped.
    InvalidSymbol,
    /// The loader's export list does not contain a required symbol.
    UndefinedSymbol,
    /// The address or displacement does not fit the relocation encoding.
    Displacement,
    /// An instruction relocation does not name an aligned instruction of the required form.
    InvalidInstruction,
    /// Insufficient memory to stage the patches.
    NoMemory,
}

#[derive(Clone, Copy)]
enum Operation {
    Address64,
    Address32,
    SignedAddress32,
    Pc32,
    ArmBranch(u32),
    ArmPage,
    ArmAddLow12,
    ArmLoadStoreLow12(u32),
}

impl Operation {
    fn new(machine: Machine, kind: u32) -> Result<Self, LinkError> {
        match (machine, kind) {
            (Machine::X86_64, R_X86_64_64) | (Machine::Aarch64, R_AARCH64_ABS64) => {
                Ok(Self::Address64)
            }
            (Machine::X86_64, R_X86_64_PC32 | R_X86_64_PLT32) => Ok(Self::Pc32),
            (Machine::X86_64, R_X86_64_32) => Ok(Self::Address32),
            (Machine::X86_64, R_X86_64_32S) => Ok(Self::SignedAddress32),
            (Machine::Aarch64, R_AARCH64_JUMP26) => Ok(Self::ArmBranch(0x1400_0000)),
            (Machine::Aarch64, R_AARCH64_CALL26) => Ok(Self::ArmBranch(0x9400_0000)),
            (Machine::Aarch64, R_AARCH64_ADR_PREL_PG_HI21) => Ok(Self::ArmPage),
            (Machine::Aarch64, R_AARCH64_ADD_ABS_LO12_NC) => Ok(Self::ArmAddLow12),
            (Machine::Aarch64, R_AARCH64_LDST8_ABS_LO12_NC) => Ok(Self::ArmLoadStoreLow12(0)),
            (Machine::Aarch64, R_AARCH64_LDST16_ABS_LO12_NC) => Ok(Self::ArmLoadStoreLow12(1)),
            (Machine::Aarch64, R_AARCH64_LDST32_ABS_LO12_NC) => Ok(Self::ArmLoadStoreLow12(2)),
            (Machine::Aarch64, R_AARCH64_LDST64_ABS_LO12_NC) => Ok(Self::ArmLoadStoreLow12(3)),
            (Machine::Aarch64, R_AARCH64_LDST128_ABS_LO12_NC) => Ok(Self::ArmLoadStoreLow12(4)),
            _ => Err(LinkError::UnsupportedRelocation(kind)),
        }
    }

    fn width(self) -> usize {
        match self {
            Self::Address64 => 8,
            Self::Address32
            | Self::SignedAddress32
            | Self::Pc32
            | Self::ArmBranch(_)
            | Self::ArmPage
            | Self::ArmAddLow12
            | Self::ArmLoadStoreLow12(_) => 4,
        }
    }

    fn encode(
        self,
        target: Placement<'_>,
        offset: usize,
        place: u64,
        symbol: u64,
        addend: i64,
    ) -> Result<Write, LinkError> {
        let address = symbol
            .checked_add_signed(addend)
            .ok_or(LinkError::Displacement)?;
        let delta = i128::from(address) - i128::from(place);
        match self {
            Self::Address64 => Ok(Write::Quad(address.to_le_bytes())),
            Self::Address32 => {
                let address = u32::try_from(address).map_err(|_| LinkError::Displacement)?;
                Ok(Write::Word(address.to_le_bytes()))
            }
            Self::SignedAddress32 => {
                let address = i32::try_from(address as i64).map_err(|_| LinkError::Displacement)?;
                Ok(Write::Word(address.to_le_bytes()))
            }
            Self::Pc32 => {
                let delta = i32::try_from(delta).map_err(|_| LinkError::Displacement)?;
                Ok(Write::Word(delta.to_le_bytes()))
            }
            Self::ArmBranch(opcode) => {
                let instruction = arm_instruction(target, offset, place)?;
                if instruction & 0xfc00_0000 != opcode {
                    return Err(LinkError::InvalidInstruction);
                }
                if delta & 3 != 0 || !(-(1 << 27)..(1 << 27)).contains(&delta) {
                    return Err(LinkError::Displacement);
                }
                let immediate = ((delta >> 2) as u32) & 0x03ff_ffff;
                Ok(Write::Word((opcode | immediate).to_le_bytes()))
            }
            Self::ArmPage => {
                let instruction = arm_instruction(target, offset, place)?;
                if instruction & 0x9f00_0000 != 0x9000_0000 {
                    return Err(LinkError::InvalidInstruction);
                }
                // This is the instruction's architectural 4 KiB page, independent of the MMU.
                let pages = i128::from(address >> 12) - i128::from(place >> 12);
                if !(-(1 << 20)..(1 << 20)).contains(&pages) {
                    return Err(LinkError::Displacement);
                }
                let immediate = pages as u32;
                let low = (immediate & 3) << 29;
                let high = ((immediate >> 2) & 0x7ffff) << 5;
                Ok(Write::Word(
                    ((instruction & !0x60ff_ffe0) | low | high).to_le_bytes(),
                ))
            }
            Self::ArmAddLow12 | Self::ArmLoadStoreLow12(_) => {
                let instruction = arm_instruction(target, offset, place)?;
                let scale = match self {
                    Self::ArmAddLow12 if instruction & 0x7fc0_0000 == 0x1100_0000 => 0,
                    Self::ArmLoadStoreLow12(scale)
                        if unsigned_offset_scale(instruction) == Some(scale) =>
                    {
                        scale
                    }
                    _ => return Err(LinkError::InvalidInstruction),
                };
                if address & ((1 << scale) - 1) != 0 {
                    return Err(LinkError::Displacement);
                }
                let immediate = ((address as u32 & 0xfff) >> scale) << 10;
                Ok(Write::Word(
                    ((instruction & !0x003f_fc00) | immediate).to_le_bytes(),
                ))
            }
        }
    }
}

fn unsigned_offset_scale(instruction: u32) -> Option<u32> {
    if instruction & 0x3b00_0000 != 0x3900_0000 {
        return None;
    }
    let size = instruction >> 30;
    let opcode = (instruction >> 22) & 3;
    let vector = instruction & (1 << 26) != 0;
    match (vector, size, opcode) {
        (true, 0, 2 | 3) => Some(4), // 128-bit vector transfers use the otherwise unused size encoding.
        (true, _, 0 | 1) | (false, 0 | 1, _) | (false, 2 | 3, 0..=2) => Some(size),
        _ => None,
    }
}

fn arm_instruction(target: Placement<'_>, offset: usize, place: u64) -> Result<u32, LinkError> {
    if place & 3 != 0 {
        return Err(LinkError::InvalidInstruction);
    }
    let instruction = target
        .bytes
        .get(offset..offset + 4)
        .and_then(|bytes| <&[u8; 4]>::try_from(bytes).ok())
        .ok_or(LinkError::InvalidInstruction)?;
    Ok(u32::from_le_bytes(*instruction))
}

enum Write {
    Word([u8; 4]),
    Quad([u8; 8]),
}

struct Patch {
    permission: Permission,
    offset: usize,
    write: Write,
}

impl Image<'_> {
    /// Populate and relocate the regions. The resolver can expose only the
    /// narrow set of symbols permitted by the module ABI.
    ///
    /// All relocation and mapping errors are detected before modifying any
    /// staging buffer. This function never maps, enables or executes the code.
    pub fn link(
        &self,
        mappings: Mappings<'_>,
        mut resolve: impl FnMut(&str) -> Option<u64>,
    ) -> Result<(), LinkError> {
        let mut mappings = [mappings.rodata, mappings.data, mappings.text];
        let ranges = self.mapping_ranges(&mappings)?;
        let mut patches = Vec::new();
        for section in self.object.sections() {
            if !matches!(section.section_type(), SHT_REL | SHT_RELA) {
                continue;
            }
            let target = self
                .object
                .section(section.info() as usize)
                .filter(|target| target.index() != 0)
                .ok_or(LinkError::Elf(ElfError::BadSection))?;
            let Some(placement) = self.sections[target.index()] else {
                continue;
            };
            if section.section_type() == SHT_REL {
                return Err(LinkError::ImplicitAddend);
            }
            let table = self
                .object
                .rela_table(section.index())
                .map_err(LinkError::Elf)?;
            for entry in table.entries().filter(|entry| entry.kind != 0) {
                let symbol = table
                    .symbols()
                    .get(entry.symbol as usize)
                    .ok_or(LinkError::InvalidSymbol)?;
                let address = self.resolve_symbol(symbol, &ranges, &mut resolve)?;
                let patch = self.patch(placement, target.size(), entry, address, &ranges)?;
                patches.try_reserve(1).map_err(|_| LinkError::NoMemory)?;
                patches.push(patch);
            }
        }
        for (permission, mapping) in PERMISSIONS.into_iter().zip(&mut mappings) {
            self.populate(permission, mapping.bytes)
                .map_err(|_| LinkError::InvalidMapping)?;
        }
        for patch in patches {
            let bytes = &mut *mappings[patch.permission as usize].bytes;
            let encoded: &[u8] = match &patch.write {
                Write::Word(word) => word,
                Write::Quad(quad) => quad,
            };
            bytes[patch.offset..patch.offset + encoded.len()].copy_from_slice(encoded);
        }
        Ok(())
    }

    fn mapping_ranges(&self, mappings: &[Mapping<'_>; 3]) -> Result<[Range<u64>; 3], LinkError> {
        let mut ranges = [0..0, 0..0, 0..0];
        for (index, (permission, mapping)) in PERMISSIONS.into_iter().zip(mappings).enumerate() {
            let region = self.region(permission);
            if mapping.bytes.len() != region.size || mapping.address % region.align as u64 != 0 {
                return Err(LinkError::InvalidMapping);
            }
            let end = mapping
                .address
                .checked_add(region.size as u64)
                .ok_or(LinkError::InvalidMapping)?;
            let range = mapping.address..end;
            if !range.is_empty()
                && ranges[..index].iter().any(|other| {
                    !other.is_empty() && range.start < other.end && other.start < range.end
                })
            {
                return Err(LinkError::InvalidMapping);
            }
            ranges[index] = range;
        }
        Ok(ranges)
    }

    fn resolve_symbol(
        &self,
        symbol: Symbol<'_>,
        ranges: &[Range<u64>; 3],
        resolve: &mut impl FnMut(&str) -> Option<u64>,
    ) -> Result<u64, LinkError> {
        match symbol.section_index() {
            SHN_ABS => Ok(symbol.value()),
            SHN_UNDEF => {
                let binding = symbol.binding();
                if !matches!(binding, STB_GLOBAL | STB_WEAK) {
                    return Err(LinkError::InvalidSymbol);
                }
                let name = symbol
                    .name()
                    .filter(|name| !name.is_empty())
                    .ok_or(LinkError::InvalidSymbol)?;
                resolve(name)
                    .or((binding == STB_WEAK).then_some(0))
                    .ok_or(LinkError::UndefinedSymbol)
            }
            index => {
                let section = self
                    .object
                    .section(index as usize)
                    .ok_or(LinkError::InvalidSymbol)?;
                let placement = self.sections[index as usize].ok_or(LinkError::InvalidSymbol)?;
                let start = symbol.value();
                let end = start
                    .checked_add(symbol.size())
                    .ok_or(LinkError::InvalidSymbol)?;
                if end > section.size() {
                    return Err(LinkError::InvalidSymbol);
                }
                let base = ranges[placement.permission as usize].start;
                base.checked_add(placement.offset as u64)
                    .and_then(|section_start| section_start.checked_add(start))
                    .ok_or(LinkError::InvalidSymbol)
            }
        }
    }

    fn patch(
        &self,
        placement: Placement<'_>,
        section_size: u64,
        entry: Rela,
        symbol: u64,
        ranges: &[Range<u64>; 3],
    ) -> Result<Patch, LinkError> {
        let operation = Operation::new(self.machine, entry.kind)?;
        let end = entry
            .offset
            .checked_add(operation.width() as u64)
            .ok_or(LinkError::TargetRange)?;
        if end > section_size {
            return Err(LinkError::TargetRange);
        }
        let offset = entry.offset as usize;
        let region_offset = placement.offset + offset;
        let address = ranges[placement.permission as usize].start + region_offset as u64;
        Ok(Patch {
            permission: placement.permission,
            offset: region_offset,
            write: operation.encode(placement, offset, address, symbol, entry.addend)?,
        })
    }
}
