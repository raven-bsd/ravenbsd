// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `asprintf`: the variadic shell over the `vasprintf` target.

crate::raven_variadic!(prefix: "", export: "asprintf", target: crate::compat::k602::vasprintf, named: 2);
