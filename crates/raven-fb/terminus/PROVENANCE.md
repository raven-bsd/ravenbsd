<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->

# Terminus Font 4.49.1 provenance

The BDF source files in `bdf/` and the accompanying `OFL.TXT`, `COPYING`,
`AUTHORS` and `README` are unmodified files extracted from the upstream
Terminus Font 4.49.1 release archive. They are retained under the SIL Open
Font License 1.1, Copyright (C) 2020 Dimitar Toshkov Zhekov, with Reserved Font
Name "Terminus Font".

* Upstream release: Terminus Font 4.49.1 (2020-12-28)
* Archive URL: <https://downloads.sourceforge.net/project/terminus-font/terminus-font-4.49/terminus-font-4.49.1.tar.gz>
* Archive size: 648345 bytes
* Archive SHA-256: `d961c1b781627bf417f9b340693d64fc219e0113ad3a3af1a3424c7aa373ef79`
* Licence file SHA-256: `c14f8d795784a547ea35e69c51dee2957bb71a1cdb492ec5321e4b61d3d97630`
* Verified before extraction against the upstream archive and the official SIL
  OFL 1.1 text at <https://openfontlicense.org/open-font-license-official-text/>.

The archive was fetched by `xtask` through the shared verified-source cache
(`build/sources/terminus/terminus-font-4.49.1.tar.gz`, pinned in
`xtask/src/distribution/mod.rs`). The extraction was performed with the system
tar; none of the upstream GPL-licensed build utilities (`bin/`, `configure`,
`Makefile`) are copied or used. Only the OFL-licensed BDF data, licence,
authors and README are included.

Selected native strikes are vendored for the build-time Rust converter:

| Size | Regular | Bold |
| --- | --- | --- |
| 6x12 | `ter-u12n.bdf` | `ter-u12b.bdf` |
| 8x16 | `ter-u16n.bdf` | `ter-u16b.bdf` |
| 10x20 | `ter-u20n.bdf` | `ter-u20b.bdf` |
| 12x24 | `ter-u24n.bdf` | `ter-u24b.bdf` |
| 16x32 | `ter-u32n.bdf` | `ter-u32b.bdf` |

`crates/raven-fb/fontgen/mod.rs` compiles these BDF files at build time into
compact bitmap and Unicode lookup tables embedded in `raven-fb` and the Pi 4
kernel. The generated tables are a modified format of Terminus Font and are
distributed under the same SIL Open Font License 1.1. Procedural fallback
shapes added for glyphs absent from the upstream BDF are part of the same
OFL-1.1 font work; RavenBSD does not claim the Reserved Font Name for the
modified bitmap tables.
