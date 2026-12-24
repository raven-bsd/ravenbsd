<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->

# Frontends

All frontends consume the same `raven-setup` model through the control plane. They differ only in
presentation and input; domain rules, plans, permissions and audit are identical.

## 1. CLI — `raven <mode>`

- Deterministic, typed, scriptable, no model calls.
- `raven <mode> [verb/args]` maps to capabilities from discovery; `--json` emits the same
  plan/report/error envelopes used by the agent.
- `raven <mode>` with no verb on a TTY may open that class/page's interactive renderer; non-TTY
  prints usage and never draws.
- Query commands: `show`, `status`, `list`, `get`, `check`, `doctor` style read capabilities.
- Mutation verbs use `--dry-run` (plan only) and `--yes` (non-interactive approval); policy may
  still require auth/confirmation. Without `--yes`, TTY prompts; non-TTY fails with a stable
  approval error.
- Existing command names are replaced by capability/mode inventory in [`migration.md`](migration.md);
  no static command backend remains in `raven-cli`.

## 2. Agent — `raven agent <mode>`

- Same engine, natural-language/planning frontend; no separate API or write path.
- `raven agent <mode> <request>` scopes capability grants/context to that class/mode;
  `raven agent <request>` without a mode is the whole-system agent.
- Tools are generated from capability JSON Schemas from discovery.
- Default is plan -> policy/approval -> apply -> verify -> report; `--dry-run`/`--yes` follow the
  common contract. Non-TTY mutations without approval fail.
- When agent service is disabled: stable `EAGENTDISABLED`; all deterministic CLI/TUI/GUI paths
  remain functional.

## 3. TUI setup frontend

- Generic renderer of the class/page/view model; no hardcoded module enum or module-specific
  renderer code.
- Supports lists/search, forms, choices, secrets, dialogs, wizards, validation, progress, help and
  the same transaction/session flows.
- Raw terminal input, resize/SIGWINCH, Unicode width, NO_COLOR/TERM=dumb/--color rules belong here,
  never in `raven-setup` or modules.
- Uses `raven-theme` semantic roles through an ANSI adapter.

## 4. Future graphical `raven-center`

- Another frontend over the same model; no parallel configuration API, no direct file writes.
- Uses RavenKit/egui on the future desktop stack; the protocol carries semantic views, lists,
  tables, dialogs, wizards, progress, help and accessibility roles.
- Layout, widgets, animations, icons and toolkit colours are frontend concerns. Module/page
  descriptions contain no terminal or egui types.
- Same session/plan/apply path and audit as CLI/agent/TUI.
- Theme comes from `raven-theme` via a desktop adapter; `rtop` and TUI also follow it.

## 5. Discoverability

`raven help`, shell completion, TUI navigation, agent tool inventory and `raven-center` navigation
are all generated from the control plane's live class descriptors. Installing/removing an `rpx`
module changes all of them without rebuilding frontends.

## 6. Accessibility and input

Protocol view nodes carry semantic roles/names/descriptions and keyboard/pointer/touch-neutral
actions. Accessibility trees, IME, clipboard, focus and gesture mapping are implemented by each
frontend adapter; modules only describe meaning and allowed actions.
