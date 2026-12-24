<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->

# raven-setup: architecture and protocol specification

Status: SPEC, rev 0. Architecture before implementation.  
Owner: Bo Maryniuk.  
Crate: `crates/raven-setup`.

`raven-setup` is the new architecture for RavenBSD's setup and system configuration surface. It
replaces the first `raven config`/`raven <mode>` implementation rather than extending it. The
target is a coherent, audit-able, agent-capable control plane usable by:

- `raven <mode>` — deterministic CLI;
- `raven agent <mode>` — optional agent frontend;
- TUI setup frontend;
- future graphical **raven-center** desktop application.

The frontend is replaceable. The model, transactions, permissions and module contracts are not.

## Authority and status

1. This specification defines the intended architecture and the public contract.
2. The crate `crates/raven-setup` is the implementation home. It starts with the protocol/model
   foundation and must not depend on the old `raven-cli`, `raven-tui`, `raven-config` or
   `userland/bin/raven` command dispatch.
3. Old `raven <mode>` code is frozen. No new feature, direct write path or UI-specific model is
   added to it while the replacement is built.
4. The old code is removed at cutover after its supported modes are replaced and tested.

Several documents are normative for separate parts of the design:

| Document | Defines |
|---|---|
| [`architecture.md`](architecture.md) | Layers, classes/pages, control plane, permissions, theme, GUI path |
| [`protocol.md`](protocol.md) | Versioned JSON messages, sessions, plans, revisions, errors, action model |
| [`modules.md`](modules.md) | Executable module packaging, `rpx install`, discovery, confinement, ownership |
| [`frontends.md`](frontends.md) | CLI, agent, TUI and future `raven-center`; theme and accessibility |
| [`migration.md`](migration.md) | What is kept, what is discarded, and the cutover/removal criteria |

## Non-negotiable invariants

- **One authoritative path.** Every human frontend and the agent use the same class capabilities,
  validation, plans, authorisation, apply and audit path. No frontend writes `/etc` directly.
- **One class owner.** A class has one owning module and one shared state/draft/transaction. Pages
  such as Network's Interfaces, Wi-Fi, Routing/DNS and Firewall share that class.
- **Frontend-neutral model.** Protocol and view descriptions contain no ANSI sequences, terminal
  dimensions, egui/ratatui types, toolkit widgets, bitmaps or rendered frames.
- **No hardcoded module registry.** Modules are discovered from installed manifests in
  `/usr/lib/raven/modules/`. `raven-cli` does not contain a static enum of configuration domains.
- **Agent is optional and never privileged by bypass.** Turning the agent off leaves the
  deterministic CLI, TUI and future `raven-center` fully functional. The agent cannot shell out,
  write files directly or skip validation/permission/audit.
- **Declarative where possible, typed always.** Operations are named capabilities with JSON
  Schema; free-form command strings are not the control-plane protocol.
- **Reversible/safe mutation.** Probe, validate, plan, approve, apply, report and rollback over a
  revisioned session. Stale plans are rejected, not repaired silently.
- **No Rust `.so` module ABI.** Modules are packaged executables speaking the serialized protocol.
- **One visual system.** `raven-theme` owns semantic roles; TUI, `rtop` and future `raven-center`
  adapt from it. Modules never emit terminal/desktop styling.
- **0.1.0 stays frozen.** This architecture is developed on its own branch/release line; it does
  not destabilise the released base OS.

## Vocabulary

| Term | Meaning |
|---|---|
| Category | Presentation grouping only (for example Network, System); no state and no transaction |
| Class | Authoritative domain unit owning state, pages, capabilities, draft and transaction |
| Module | Independently installable service/executable that owns one class |
| Mode | Top-level CLI/agent domain name (`config`, `net`, `svc`, …) |
| Page | A view within a class (Interfaces, Wi-Fi, Routing/DNS, Firewall) |
| Capability | Named typed operation exposed by a module (`probe`, `set-hostname`, …) |
| View | Declarative page/form/list/dialog/wizard description rendered by a frontend |
| Session | Revision-bound draft on one class |
| Plan | Validated, human-readable change description bound to a class revision |
| Apply report | Result of applying a plan, including new revision and rollback/error details |

## How the pieces fit

```text
raven CLI     raven agent     TUI        raven-center (future GUI)
       \            |            |              /
        \           |            |             /
         ┌────────────────────────────────────────┐
         │ raven-setup model: classes, views,     │
         │ actions, sessions, plans, reports      │
         └────────────────────────────────────────┘
                           │ versioned JSON IPC
         ┌────────────────────────────────────────┐
         │ control plane: registry, sessions,     │
         │ auth, policy, audit                    │
         └────────────────────────────────────────┘
                           │
       ┌───────────────┬───────────────┬─────────────────┐
       │ network       │ system/users  │ storage / future│
       │ module        │ module        │ modules (rpx)   │
       └───────┬───────┴───────┬───────┴────────┬────────┘
               │               │                │
            netd/pf/wlan    svcd/account db   blockd/UFS
```

A module owns domain logic and the authoritative system interface. The control plane owns module
discovery, session routing, authorisation and audit. A frontend owns presentation and interaction
only.
