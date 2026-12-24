<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->

# Migration and cutover

The first `raven` implementation is replaced, not extended. During development the old binary may
remain for 0.1.0/baseline compatibility, but old modules receive no new feature work.

## 1. Current command disposition

| Current surface | New home / disposition |
|---|---|
| `raven config check/show/get` | Config/capability queries over control plane; keep strict validation logic only |
| `raven config` TUI | Generic TUI renderer over `View`; no hardcoded modules |
| `raven net ...` | Network class module + capabilities; read and plan/apply, Network owns Wi-Fi/firewall pages |
| `raven users ...` | Users class module through control plane |
| `raven svc ...` | Services class module through control plane |
| `raven status` / `raven doctor` | Observation/diagnostics capabilities |
| `raven theme ...` | Appearance class module; `raven-theme` stays semantic source |
| `raven version/help/completion` | Thin CLI/meta frontend; help/completion generated from descriptors |
| `raven agent ...` | New optional agent frontend over the same capabilities |

No compatibility layer may keep old direct file writers or old module enums alive as a second
mutation path.

## 2. Good bits to move

Move only after new contracts/tests exist:

- strict TOML parsing/merge/schema validation from `raven-config` (as internal module logic);
- domain validation rules from existing config/network/users code, re-expressed as module
  validation/plans;
- `raven-auth` hashing/authentication and existing service APIs (`netd`, `svcd`, `pf`, `blockd`);
- `raven-output` JSON/error envelope conventions where compatible with the new protocol;
- `raven-theme` semantic palette/theme loading;
- existing `raven-ipc`/`raven-scheme`/service manifest/transport infrastructure where suitable.

Discard or rewrite:

- `crates/raven-tui` hardcoded module registry/renderer and direct `/etc` writers;
- old `crates/raven-cli` command handlers/host fake backends/static command table;
- `userland/bin/raven/src/admin.rs` special dispatch and TUI launch logic;
- per-module UI/terminal code and duplicate palette values;
- any route that mutates passwd/shadow/group or `/etc/raven/conf.d` directly from a frontend.

## 3. Crate and workspace plan

- `crates/raven-setup` is the new architectural core, frontend-neutral and independent of old
  crates.
- Module implementations live in separate executable packages/crates; frontends (`raven` binary,
  TUI, future `raven-center`) remain thin clients.
- If modules need protocol types independently, split `raven-setup-protocol` from the engine
  before introducing that dependency; never link modules to UI/control-plane internals.
- The old crates may coexist only while the replacement is incomplete; they are deleted at
  cutover, not left as hidden fallback.

## 4. Cutover criteria

Replace `/usr/sbin/raven` and remove old code only after:

1. The architecture/protocol docs are accepted and frozen for implementation.
2. Every old mode is either implemented as capabilities or explicitly retired by owner decision.
3. No new path writes system files directly; all mutation goes through module plan/apply.
4. CLI, agent (or explicit agent-disabled behavior), TUI and (when available) `raven-center` use
   the same model and tests.
5. Dynamic discovery works for installed `rpx` module packages; unknown/degraded modules fail
   clearly without breaking the rest.
6. Unit, Clippy, qtest, image and Pi checks pass; stale plan/conflict/denial/rollback tests pass.

At cutover, delete old command handlers, old TUI model/renderer, `admin.rs` special dispatch and
dead tests/docs in the same change series. The GUI `raven-center` is then an additional frontend,
not a new configuration architecture.
