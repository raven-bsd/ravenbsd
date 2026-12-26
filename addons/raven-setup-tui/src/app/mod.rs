// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Interactive frontend state machine over the generic control plane.

mod choice;
mod search;
mod state;

pub use choice::ChoicePickerState;
pub use search::SearchState;
pub use state::{
    App, ApplyAllEntry, ApplyAllFocus, ApplyAllPage, ApplyAllRow, ApplyAllState,
    CapabilityPickerState, FocusItem, OperationListState, Overlay, PageState, PlanOverlay,
    QuitChoice, SchemaOverlayState, Screen, TransactionListState,
};
