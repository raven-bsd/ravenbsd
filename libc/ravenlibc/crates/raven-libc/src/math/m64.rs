// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! `powr` and `compoundn`.

binary!(powr, raven_libc_m::powr);
binaryf!(powrf, raven_libc_m::powrf);
compoundn!(compoundn, raven_libc_m::compoundn);
compoundn_f32!(compoundnf, raven_libc_m::compoundnf);
