// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Checked, non-executing preparation of relocatable kernel objects.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::vec::Vec;
use raven_elf::{
    ElfError, Machine,
    inspect::{Object, SHT_NOBITS, SHT_PROGBITS},
};

mod entry;
mod link;
mod trust;
pub use entry::{EntryError, EntryPoints};
pub use link::{LinkError, Mapping, Mappings};
pub use trust::{
    AllowedModule, ModuleMetadata, ModuleTrust, TrustError, TrustedKey, VerifiedModule,
    pack_signed_module,
};

const SHF_WRITE: u64 = 0x1;
const SHF_ALLOC: u64 = 0x2;
const SHF_EXECINSTR: u64 = 0x4;
const SHF_TLS: u64 = 0x400;
const SHF_COMPRESSED: u64 = 0x800;

/// Final permissions. The loader populates and relocates memory before enabling execution.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Permission {
    /// Constant data.
    ReadOnly,
    /// Mutable data and BSS.
    ReadWrite,
    /// Machine instructions.
    ReadExecute,
}

/// Memory requirements for one separately mapped permission class.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Region {
    /// Byte count rounded up to a page boundary. An unused region has size zero.
    pub size: usize,
    /// Required alignment of the region's base.
    pub align: usize,
}

/// Why an object or output buffer could not be used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LayoutError {
    /// The file is not a relocatable object for the kernel's architecture.
    Elf(ElfError),
    /// The requested page size is zero or not a power of two.
    InvalidPageSize,
    /// An allocated section has an unsupported type, flags, alignment or file extent.
    InvalidSection(usize),
    /// An allocated section asks to be both writable and executable.
    WritableAndExecutable(usize),
    /// The object contains no executable bytes.
    MissingText,
    /// A size cannot be represented, including when adding alignment padding.
    SizeOverflow,
    /// There is insufficient memory for the section table.
    NoMemory,
    /// The destination is not the exact size of the selected region.
    RegionSize,
}

#[derive(Clone, Copy, Debug)]
struct Placement<'a> {
    permission: Permission,
    offset: usize,
    bytes: &'a [u8],
}

/// An ELF object's checked section placement. Authentication, relocations and
/// mapping are separate and must succeed before any code is called.
#[derive(Debug)]
pub struct Image<'a> {
    object: Object<'a>,
    machine: Machine,
    regions: [Region; 3],
    sections: Vec<Option<Placement<'a>>>,
}

impl<'a> Image<'a> {
    /// Plan only sections bearing `SHF_ALLOC`, preserving ELF section order in each region.
    pub fn parse(bytes: &'a [u8], machine: Machine, page_size: usize) -> Result<Self, LayoutError> {
        if !page_size.is_power_of_two() {
            return Err(LayoutError::InvalidPageSize);
        }
        let object = Object::parse_relocatable(bytes, machine).map_err(LayoutError::Elf)?;
        let mut sections = Vec::new();
        sections
            .try_reserve_exact(object.section_count())
            .map_err(|_| LayoutError::NoMemory)?;
        let mut regions = [Region {
            size: 0,
            align: page_size,
        }; 3];
        for section in object.sections() {
            let flags = section.flags();
            if flags & SHF_ALLOC == 0 {
                sections.push(None);
                continue;
            }
            let invalid = LayoutError::InvalidSection(section.index());
            let permission = match flags & (SHF_WRITE | SHF_EXECINSTR) {
                SHF_WRITE => Permission::ReadWrite,
                SHF_EXECINSTR => Permission::ReadExecute,
                0 => Permission::ReadOnly,
                _ => return Err(LayoutError::WritableAndExecutable(section.index())),
            };
            if flags & (SHF_TLS | SHF_COMPRESSED) != 0 {
                return Err(invalid);
            }

            let alignment = usize::try_from(section.align().max(1)).map_err(|_| invalid)?;
            if !alignment.is_power_of_two() {
                return Err(invalid);
            }
            let size = usize::try_from(section.size()).map_err(|_| LayoutError::SizeOverflow)?;
            let bytes = match section.section_type() {
                SHT_PROGBITS => {
                    let bytes = section.data();
                    if bytes.len() != size {
                        return Err(invalid);
                    }
                    bytes
                }
                SHT_NOBITS if permission != Permission::ReadExecute => &[],
                _ => return Err(invalid),
            };

            let region = &mut regions[permission as usize];
            let offset = align_up(region.size, alignment)?;
            region.size = offset.checked_add(size).ok_or(LayoutError::SizeOverflow)?;
            region.align = region.align.max(alignment);
            sections.push(Some(Placement {
                permission,
                offset,
                bytes,
            }));
        }
        if !sections.iter().flatten().any(|section| {
            section.permission == Permission::ReadExecute && !section.bytes.is_empty()
        }) {
            return Err(LayoutError::MissingText);
        }
        for region in &mut regions {
            region.size = align_up(region.size, page_size)?;
        }
        Ok(Self {
            object,
            machine,
            regions,
            sections,
        })
    }

    /// Look up the size and base alignment for a permission class.
    #[must_use]
    pub fn region(&self, permission: Permission) -> Region {
        self.regions[permission as usize]
    }

    /// Translate an allocated ELF section index to its permission class and relative offset.
    #[must_use]
    pub fn placement(&self, index: usize) -> Option<(Permission, usize)> {
        let section = self.sections.get(index)?.as_ref()?;
        Some((section.permission, section.offset))
    }

    /// Populate a region in writable backing memory, including BSS and zeroed padding.
    pub fn populate(
        &self,
        permission: Permission,
        destination: &mut [u8],
    ) -> Result<(), LayoutError> {
        if destination.len() != self.region(permission).size {
            return Err(LayoutError::RegionSize);
        }
        destination.fill(0);
        for section in self.sections.iter().flatten() {
            if section.permission == permission {
                let end = section.offset + section.bytes.len();
                destination[section.offset..end].copy_from_slice(section.bytes);
            }
        }
        Ok(())
    }
}

fn align_up(value: usize, align: usize) -> Result<usize, LayoutError> {
    let mask = align - 1;
    value
        .checked_add(mask)
        .map(|rounded| rounded & !mask)
        .ok_or(LayoutError::SizeOverflow)
}

#[cfg(test)]
#[path = "layout_ut.rs"]
mod tests;

#[cfg(test)]
#[path = "trust_ut.rs"]
mod trust_tests;
