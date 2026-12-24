<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->

# Architecture

## 1. Layers

### 1.1 Modules (domain providers)

A module is an executable service with a manifest. It owns one configuration **class** and all
pages/capabilities of that class. It contains:

- authoritative probe logic for its domain;
- typed validation;
- change planning and diffs;
- apply through the authoritative system service (for example `netd`, `svcd`, `blockd`);
- rollback/error reporting and audit records;
- no terminal/desktop code and no direct UI state.

A module may own only one class because a class has one state model, one draft session and one
transaction boundary. Network, for example, is one class with pages for Interfaces, Wi-Fi,
Routing/DNS, Firewall and Diagnostics. Wi-Fi and Firewall are not separate modules fighting over
the same state.

### 1.2 Control plane

The control plane (`ravend` or an existing privileged service-host role) is the only entry point
frontends use to reach modules. It owns:

- module manifest discovery and handshake;
- class/mode registry and capability schema;
- session and revision storage routing;
- authentication/authorisation policy and capability grants;
- plan binding and stale-revision rejection;
- append-only audit records;
- module lifecycle (start/stop/restart/conflict/unavailable).

It does not implement network/user/storage rules itself. It routes typed messages to the owning
module and enforces policy around them.

### 1.3 Frontends

`raven-setup` defines the model and protocol. Frontends are clients:

- `raven <mode>` — deterministic CLI and scriptable JSON output;
- `raven agent <mode>` — optional agent frontend;
- TUI setup screen — generic renderer over `View`;
- future `raven-center` — graphical Control Center.

No frontend owns files or system mutation. A frontend may have local interaction state (cursor,
open dialog, unsaved draft) but the draft's authoritative copy lives in the control-plane session.

## 2. Classes, categories and pages

```text
Category: Network
  Class: network (module raven-module-network)
    Page: overview
    Page: interfaces
    Page: wifi
    Page: routing_dns
    Page: firewall
    Page: diagnostics
```

- **Category** groups classes in navigation (for example System contains `users`, `services`,
  `time`, `storage`, `logging`, `appearance`).
- **Class** owns one shared state graph and one transaction.
- **Page** is a view into that class. Pages share the class draft and revision.
- A page is declarative: sections, fields, choices, lists/tables, dialogs/wizards, help, validation
  and actions. It is not a set of terminal coordinates.

Changing Wi-Fi or an interface in the Network draft can update Firewall/interface choices in the
same draft and is validated/planned/applied as one Network plan. A module may call different
backends internally (`netd`, `pf`, etc.) while exposing one class transaction.

## 3. Sessions and transactions

```text
open_session(class)
  -> probe(class, session) -> state + revision
  -> draft edits (set field / invoke action)
  -> validate(draft) -> errors | ok
  -> plan(draft) -> plan id + diff + targets + warnings + expiry
  -> apply(plan id, revision, approval) -> report + new revision
  -> rollback/close on failure/cancel
```

Rules:

- A session belongs to one class and one principal/session identity.
- `probe` returns current state and a monotonically increasing revision for that class.
- A plan is bound to the base revision and expires on class change.
- Applying a stale plan returns a conflict; the frontend must refresh or explicitly discard/replan.
- Apply is atomic at the class boundary from the frontend's perspective. Partial backend failures
  return a report with applied/not-applied facts and a rollback path; they are never reported as
  success.
- Dry-run is `plan` without `apply`, using the exact same code path.
- Secrets are write-only in views; plan/report/audit contain redactions, never plaintext secrets.

## 4. Module lifecycle and ownership

- Installed modules live under `/usr/lib/raven/modules/<id>/` with `module.toml` and an executable.
- `rpx install raven-module-<name>` installs the package; the control plane validates the manifest,
  launches the module in its confined service identity and exposes its class/mode after handshake.
- Installing a module does not grant root. The manifest declares requested capabilities; the
  control plane policy and authorisation still decide every mutation.
- Each class has exactly one owner. Two modules claiming the same class fail validation; the
  second is not exposed.
- A module crash invalidates its sessions; the control plane marks the class unavailable and
  leaves other classes/frontends working.

## 5. Permissions and audit

- Read capabilities may be available to ordinary sessions; mutations require capability and user
  authorisation.
- Policy is per principal, class, action and scope; an agent session can be limited to a mode
  (for example `agent net` cannot touch users/storage).
- Every plan, apply, refusal, conflict and rollback carries principal, session, class, revision,
  plan hash and outcome in the audit log. Secrets are redacted.
- Frontends never receive an API that bypasses module validation or policy.

## 6. Agent as optional client

`raven-agentd` and any model/runtime are optional services:

- disabled at boot or runtime; no boot dependency, no hidden network/model calls when off;
- all deterministic commands, TUI and `raven-center` continue to work;
- agent tools are generated from capability schemas, not hand-written per module;
- the agent uses structured `probe/validate/plan/apply` calls and needs policy approval; it cannot
  execute raw shell commands through the setup plane;
- audit records identify the agent principal separately from human operators.

## 7. Graphical desktop path

The protocol is designed for a GUI from the start, not converted from a TUI later:

- View model includes lists/tables, multi-page wizards, modal dialogs, progress/cancel, validation
  state, search, help and accessibility metadata.
- Layout is resolved by the frontend; no fixed columns, terminal widths or ANSI attributes exist
  in the protocol.
- Symbolic icons/themes are references; no bitmaps or toolkit objects cross the boundary.
- The future **raven-center** uses the same model via a RavenKit/egui adapter. It does not add a
  parallel configuration API or write files itself.
- TUI uses the same model through a constrained terminal renderer.

## 8. Theme and presentation

`raven-theme` defines semantic roles (surface, panel, border, foreground, muted, selection, focus,
accent, success/warning/error/info, input, status, etc.). Each frontend adapts those roles:

- ANSI/TUI and `rtop`;
- future RavenKit/egui desktop;
- CLI/JSON stays unstyled semantic data.

Modules never choose colours, fonts or terminal escapes.

## 9. Crate boundaries

`crates/raven-setup` is the new home. It may grow internal modules for protocol, model, session and
client primitives. It must not depend on old `raven-cli`, `raven-tui`, `raven-config` or
`userland/bin/raven`.

Module implementations remain separate executable packages/crates. Frontends remain thin
binaries/crates. If module packages need the protocol without the engine, split a
`raven-setup-protocol` crate before allowing that dependency; do not make modules link UI or
control-plane internals.
