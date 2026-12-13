// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
//!
//! `<stdlib.h>`, `<search.h>` and `<getopt.h>` exports, exit machinery first
//! (`02-api-surface` I17 Z02, C60c).

pub(crate) mod exit;
// The exit registry's file is `stdlib/atexit.rs`, but the module is declared from `lib.rs` so
// its host unit tests build although `stdlib` itself is target-only (C61 integration).

pub(crate) mod a64l;
pub(crate) mod abs;
pub(crate) mod argz;
pub(crate) mod at_quick_exit;
pub(crate) mod atof;
pub(crate) mod atoi;
pub(crate) mod bsearch;
pub(crate) mod clearenv;
pub(crate) mod div;
pub(crate) mod drand48;
pub(crate) mod ecvt_r;
pub(crate) mod env_support;
pub(crate) mod environ;
pub(crate) mod erand48;
pub(crate) mod fallocate64;
pub(crate) mod free_sized;
pub(crate) mod getenv;
pub(crate) mod getenv_r;
pub(crate) mod getopt;
pub(crate) mod getopt_long;
pub(crate) mod getopt_long_only;
pub(crate) mod getopt_support;
pub(crate) mod getsubopt;
pub(crate) mod heapsort;
pub(crate) mod initstate;
pub(crate) mod insque;
pub(crate) mod jrand48;
pub(crate) mod l64a;
pub(crate) mod lcong48;
pub(crate) mod lfind;
pub(crate) mod lrand48;
pub(crate) mod lsearch;
pub(crate) mod mbstowcs;
pub(crate) mod mergesort;
pub(crate) mod mkdtemp;
pub(crate) mod mkstemp;
pub(crate) mod mktemp;
#[path = "_mktemp.rs"]
pub(crate) mod mktemp_legacy;
pub(crate) mod mrand48;
pub(crate) mod nrand48;
pub(crate) mod optarg;
pub(crate) mod opterr;
pub(crate) mod optind;
pub(crate) mod optopt;
pub(crate) mod optreset;
pub(crate) mod posix_fadvise64;
pub(crate) mod putenv;
pub(crate) mod qsort;
pub(crate) mod qsort_r;
pub(crate) mod rand;
pub(crate) mod rand_r;
pub(crate) mod rand_state;
pub(crate) mod random;
#[path = "srandom_r.rs"]
pub(crate) mod random_r;
pub(crate) mod recallocarray;
pub(crate) mod remque;
pub(crate) mod search_support;
pub(crate) mod secure_getenv;
pub(crate) mod seed48;
pub(crate) mod setenv;
pub(crate) mod setstate;
pub(crate) mod sort_support;
pub(crate) mod srand;
pub(crate) mod srand48;
pub(crate) mod srand_deterministic;
pub(crate) mod srandom;
pub(crate) mod strtod_l;
pub(crate) mod strtof;
pub(crate) mod strtof_l;
pub(crate) mod strtol;
pub(crate) mod strtold;
pub(crate) mod strtold_l;
pub(crate) mod strtoll_l;
pub(crate) mod strtonum;
pub(crate) mod strtoq;
pub(crate) mod strtoul;
pub(crate) mod strtoull_l;
pub(crate) mod strtouq;
pub(crate) mod suboptarg;
pub(crate) mod system;
pub(crate) mod tdelete;
pub(crate) mod tdestroy;
pub(crate) mod tempnam;
pub(crate) mod tfind;
pub(crate) mod tsearch;
pub(crate) mod twalk;
pub(crate) mod unsetenv;
pub(crate) mod wcstombs;

#[allow(non_snake_case)] // the C symbol is `_Exit`
pub(crate) mod _Exit;
pub(crate) mod abort;
