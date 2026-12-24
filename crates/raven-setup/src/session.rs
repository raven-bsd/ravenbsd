// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Revisioned setup sessions and transactions.
//!
//! A session owns one class draft and is bound to the class revision observed by `probe`. Plans
//! are produced from a session and applied only when the revision is still current. Rejected or
//! stale plans change nothing; apply reports the resulting revision and rollback information.
//! See `architecture/raven-setup/protocol.md` in `ravenbsd-prjmgmt`.
