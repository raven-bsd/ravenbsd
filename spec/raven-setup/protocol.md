<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->

# Protocol

Transport: Raven IPC/scheme messages carrying UTF-8 JSON. The schema is canonical; any binary
transport later must preserve the same JSON model. Protocol name `raven-setup`, major `1`, minor
`0` at this revision.

## 1. Envelope

Every request and response carries version and correlation fields:

```json
{
  "protocol": "raven-setup",
  "version": { "major": 1, "minor": 0 },
  "id": "req-42",
  "method": "probe",
  "params": {}
}
```

```json
{
  "protocol": "raven-setup",
  "version": { "major": 1, "minor": 0 },
  "id": "req-42",
  "ok": true,
  "result": {}
}
```

Errors are typed, not free-form:

```json
{
  "protocol": "raven-setup",
  "version": { "major": 1, "minor": 0 },
  "id": "req-42",
  "ok": false,
  "error": {
    "code": "ESTALE",
    "message": "class revision changed",
    "class": "network",
    "session": "s-7",
    "details": { "expected": 12, "current": 14 }
  }
}
```

Stable error classes include `EUSAGE`, `EUNAVAILABLE`, `EAUTH`, `EDENIED`, `EVALIDATION`,
`ECONFLICT`/`ESTALE`, `EAPPLY`, `EROLLBACK`, `EAGENTDISABLED`, `EPROTO`. New detail fields are
minor-version additions; changing meaning or required shape is major.

## 2. Model objects

### 2.1 Class descriptor

Returned by discovery (`describe`), never hand-written per frontend:

```json
{
  "id": "network",
  "category": "network",
  "title": "Network",
  "module": "raven-module-network",
  "version": "1.0.0",
  "pages": [
    { "id": "overview", "title": "Overview" },
    { "id": "interfaces", "title": "Interfaces" },
    { "id": "wifi", "title": "Wi-Fi" },
    { "id": "routing_dns", "title": "Routing and DNS" },
    { "id": "firewall", "title": "Firewall" }
  ],
  "capabilities": [
    {
      "id": "interfaces.address",
      "kind": "mutation",
      "summary": "Set interface addressing",
      "schema": { "type": "object", "properties": {} }
    }
  ]
}
```

Capabilities are also the agent tool definitions. Human view descriptions and agent schemas are
derived from the same class descriptor/capability metadata; no separate agent API exists.

### 2.2 View

A page returns a frontend-neutral view plus state. View nodes are semantic widgets, not drawing
instructions:

```json
{
  "class": "network",
  "page": "interfaces",
  "revision": 14,
  "state": { "hostname": "raven", "interfaces": [] },
  "view": {
    "title": "Interfaces",
    "sections": [
      {
        "id": "addressing",
        "title": "Addressing",
        "fields": [
          { "id": "hostname", "type": "text", "label": "Hostname", "value": "raven" },
          { "id": "mode", "type": "choice", "label": "Mode",
            "choices": ["dhcp", "static"], "value": "dhcp" }
        ]
      }
    ],
    "actions": [
      { "id": "validate", "label": "Validate", "kind": "primary" },
      { "id": "plan", "label": "Preview changes", "kind": "secondary" }
    ]
  }
}
```

Supported widget/type vocabulary (extended additively): text, secret, choice, toggle/checkbox,
list, table, multiline, static text, group/section, dialog/modal, wizard/page stack, progress,
confirmation, error/summary, action bar. Every node has stable `id`, `label` and optional
`help`, `role`, `keywords`, `disabled`, `validation` and accessibility fields.

### 2.3 State and revision

`probe` returns current class state and revision:

```json
{
  "class": "network",
  "revision": 14,
  "summary": "eth0 dhcp; wlan0 connected",
  "state": {},
  "updated_at": "2026-12-24T14:00:00Z"
}
```

Revisions are module-owned, opaque tokens/numbers that change on every successful mutation.
Frontends only compare equality/order as specified by the module.

## 3. Methods

### 3.1 Discovery

- `describe` — return the installed class/module descriptors (control plane).
- `schema` — return a capability's JSON Schema and action metadata.

`raven help`, completion, TUI navigation, `raven agent` tool schemas and `raven-center` pages are
all derived from discovery; none have a static table of modes.

### 3.2 Sessions

- `open_session { class }` -> `{ session, classification/revision, state }`
- `close_session { session }`
- `probe { class, session? }` -> state + revision
- `view { session, page }` -> view + state + revision + validation summary
- `edit { session, action: set|add|remove|invoke, element, value }` -> updated draft/revision
- `validate { session }` -> `{ valid, errors[] }`
- `plan { session }` -> `{ plan_id, base_revision, diff[], targets[], warnings[], expires }`
- `apply { session, plan_id, base_revision, approval }` -> `{ applied, revision, report, rollback }`
- `refresh { session }` -> re-probe and discard/merge stale draft per policy
- `cancel { session, plan_id? }`

Draft edits are not system changes. `apply` re-checks revision and permissions. A plan is consumed
on apply (or explicitly cancelled); it cannot be replayed blindly.

### 3.3 Plan/report shape

Plan items name target, before/after and sensitive redaction:

```json
{
  "target": "eth0",
  "action": "set",
  "field": "mode",
  "before": "dhcp",
  "after": "static",
  "sensitive": false
}
```

Apply report:

```json
{
  "applied": true,
  "class": "network",
  "revision": 15,
  "plan_id": "p-8",
  "steps": [
    { "step": "write-dropin", "status": "ok" },
    { "step": "netd-reload", "status": "ok" }
  ],
  "rollback": { "available": true, "token": "r-8" }
}
```

Partial failure returns `ok: false` with `EAPPLY`/`EROLLBACK`, the steps attempted and the actual
post-apply state/revision. It never claims success before verification.

## 4. Module manifest and handshake

`module.toml` declares identity, class, version, protocol range, executable, service identity,
declared privileges, dependencies and packaging metadata. On start the control plane sends
`hello`; the module answers with protocol version and class descriptor. Incompatible major or
duplicate class owner is rejected; the class remains unavailable with a diagnostic. Module
messages use the same envelope and methods; the control plane mediates sessions, auth and audit.

## 5. Authorisation and secrets

- `open_session`/`probe` may be read-only. `plan` is side-effect free. `apply` requires an
  authorised principal and capability grant.
- Approval token/policy is checked by the control plane, not trusted from the frontend.
- Secret values are accepted on input and redacted in `view`, `plan`, `report`, `audit`; modules
  never echo plaintext secrets.

## 6. Versioning

- Additive optional fields and new error details: minor.
- Removing/renaming fields, changing semantics or required structure: major.
- A module declares `protocol = { min = 1, max = 1 }`. The control plane rejects incompatible
  modules with `EPROTO` and leaves other modules unaffected.
- Protocol version is independent of Rust toolchain/version. Modules built with 1.97.1 and later
  compilers share the protocol as long as major/minor compatibility holds.
