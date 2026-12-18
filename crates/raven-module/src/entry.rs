// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Lookup of module lifecycle entry points before any code is executable.

use raven_elf::{
    ElfError, Machine,
    inspect::{SHT_SYMTAB, STB_GLOBAL, STT_FUNC, Symbol},
};

use crate::{Image, Permission};

/// Required entry symbols, expressed as byte offsets in the executable region.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EntryPoints {
    /// `raven_module_init`, called after relocation and mapping.
    pub init: usize,
    /// `raven_module_fini`, called when the loader retires the module.
    pub fini: usize,
}

/// Why entry points could not be located.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryError {
    /// The module's symbol table is invalid.
    Elf(ElfError),
    /// An entry symbol is missing.
    MissingEntry,
    /// An entry has more than one declaration.
    DuplicateEntry,
    /// An entry is not a valid global function in the executable region.
    InvalidEntry,
}

impl Image<'_> {
    /// Resolve the lifecycle entry symbols required by the Raven module ABI.
    pub fn entry_points(&self) -> Result<EntryPoints, EntryError> {
        let mut init = None;
        let mut fini = None;
        for section in self.object.sections() {
            if section.section_type() != SHT_SYMTAB {
                continue;
            }
            let symbols = self
                .object
                .symbol_table(section.index())
                .map_err(EntryError::Elf)?;
            for index in 1..symbols.len() {
                let symbol = symbols
                    .get(index)
                    .ok_or(EntryError::Elf(ElfError::BadSection))?;
                let entry = match symbol.name() {
                    Some("raven_module_init") => &mut init,
                    Some("raven_module_fini") => &mut fini,
                    _ => continue,
                };
                if entry.is_some() {
                    return Err(EntryError::DuplicateEntry);
                }
                *entry = Some(self.entry_offset(symbol)?);
            }
        }
        Ok(EntryPoints {
            init: init.ok_or(EntryError::MissingEntry)?,
            fini: fini.ok_or(EntryError::MissingEntry)?,
        })
    }

    fn entry_offset(&self, symbol: Symbol<'_>) -> Result<usize, EntryError> {
        if symbol.kind() != STT_FUNC || symbol.binding() != STB_GLOBAL || symbol.size() == 0 {
            return Err(EntryError::InvalidEntry);
        }
        let section = usize::from(symbol.section_index());
        let (Permission::ReadExecute, offset) =
            self.placement(section).ok_or(EntryError::InvalidEntry)?
        else {
            return Err(EntryError::InvalidEntry);
        };
        let size = self
            .object
            .section(section)
            .ok_or(EntryError::InvalidEntry)?
            .size();
        let start = symbol.value();
        if start
            .checked_add(symbol.size())
            .is_none_or(|end| end > size)
        {
            return Err(EntryError::InvalidEntry);
        }
        let entry = offset + start as usize;
        if self.machine == Machine::Aarch64 && entry & 3 != 0 {
            return Err(EntryError::InvalidEntry);
        }
        Ok(entry)
    }
}
