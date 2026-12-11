// SPDX-License-Identifier: MIT
// Copyright (c) 2024 reuben olinsky

//! Main entry for the `brush` shell.

fn main() {
    if std::env::var_os("BRUSH_DEBUG_ARGV").is_some() {
        eprintln!("BRUSH-ARGV {:?}", std::env::args_os().collect::<Vec<_>>());
    }
    brush_shell::entry::run();
}
