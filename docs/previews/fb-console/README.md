<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->

# RavenBSD framebuffer previews

These archived previews use the former 5% margins. Regenerating them uses the
current centered grid of complete cells.

Host-rendered framebuffer artifacts from the production `raven-fb` text renderer
and native Terminus 4.49.1 strikes (12x24 at 1920x1080, 8x16 at 1024x600,
and 10x20 at 1280x720, all native 1:1 pixels inside the 5% safe area). Each unscaled PNG
is a lossless copy of the framebuffer layout pixels; `*-3x.png` files are exact integer
nearest-neighbour crops of those same pixels. They are software previews, not physical
HDMI monitor captures.

Regenerate with:

`cargo run --manifest-path tests/fixtures/fb-previews/Cargo.toml -- docs/previews/fb-console`
