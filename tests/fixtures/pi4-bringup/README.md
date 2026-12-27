<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->

# pi4-bringup fixtures

Host-side markers for `scripts/pi4-serial.sh`. No board transcript is included: the real
evidence must come from the owner's REL3 capture.

| File | Purpose |
|---|---|
| `expected-sequence.txt` | Ordered marker table (`stage|marker|meaning`) printed by `--markers` and mirrored in `docs/pi4-bringup.md`. The REL3 gate file remains authoritative. |
