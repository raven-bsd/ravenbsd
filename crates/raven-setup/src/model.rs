// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Frontend-neutral configuration model.
//!
//! A class owns the authoritative state, pages, fields, actions and transaction boundary. A
//! category only groups classes for presentation. The model carries semantic descriptions; each
//! frontend renders them with its own widgets (TUI, CLI/JSON, agent or future `raven-center`).
//! See `architecture/raven-setup/architecture.md` and
//! `architecture/raven-setup/protocol.md` in `ravenbsd-prjmgmt`.
