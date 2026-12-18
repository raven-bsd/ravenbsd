// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Host tests compiling the production device-DMA selection and translation.
#![cfg_attr(not(test), no_std)]
#![cfg(test)]
mod fdt {
    pub use raven_fdt_lite::{Fdt, Node, translate_address};
}
#[path = "../../../../kernel/src/driver/dma_fdt.rs"]
mod dma_fdt;
#[path = "../../../../kernel/src/driver/dma_range.rs"]
mod dma_range;
mod dma_ut;
