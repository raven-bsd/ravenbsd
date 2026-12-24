// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Checksummed durable transaction/operation journal.

pub mod record;
pub mod store;

pub use record::{JournalRecord, OperationJournal, TransactionJournal};
pub use store::JournalStore;
