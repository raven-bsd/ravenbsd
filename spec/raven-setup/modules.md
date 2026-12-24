<!-- SPDX-License-Identifier: BSD-3-Clause -->
<!-- Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors -->

# Modules and packaging

## 1. Module package

A module is an independently installable executable plus manifest, installed by `rpx` like a
YaST module package:

```text
/usr/lib/raven/modules/network/
  module.toml
  network-module
  icons/            # optional symbolic assets/metadata
  locale/           # optional translations
```

`module.toml` declares:

- id, title, version, class id and category;
- protocol range (`min`/`max`, major/minor);
- executable path and service identity/args;
- requested capabilities/privileges (declared, not automatically granted);
- dependencies and compatible module/package versions;
- metadata used only by packaging/discovery.

Example package name: `raven-module-network`, exposing mode `net` and class `network`.

## 2. No `.so` plugin ABI

The module boundary is a process + serialized protocol, not Rust dylib ABI. Rust has no stable
dylib ABI; modules built with different compilers or profiles must interoperate. The module
process is also an isolation boundary:

- crash/panic in a module does not take down `raven`, the TUI or `raven-center`;
- installed modules cannot inspect or corrupt frontend memory;
- privilege grants and confinement are per process;
- modules can be upgraded/removed independently.

If a `.so` container is ever desired for embedding, it runs inside a dedicated module-host
process behind a small versioned C ABI with serialized requests; it is never loaded into the
control plane, CLI or GUI.

## 3. Install / discover / upgrade / remove

1. `rpx install raven-module-network` verifies and unpacks the signed package atomically,
   registers it in the package database, and does not run arbitrary post-install scripts.
2. The control plane scans/watches `/usr/lib/raven/modules/*/module.toml`, starts eligible modules
   in their confined service identities, performs `hello`/handshake and validates their class
   descriptor and protocol range.
3. Only after validation does the class/mode appear in discovery, CLI help, agent tools, TUI and
   `raven-center`.
4. `rpx remove` stops the module, removes its registry entry and mode; configuration data is not
   silently deleted. Removal of a running session invalidates it cleanly.
5. Module upgrade starts the new version beside/after draining old sessions; schemas/state
   migrations remain module-owned and must be represented as plans or explicit versioned
   migrations.

No rebuild or restart of `raven`/`raven-center` is needed to add a module.

## 4. Ownership and dependencies

- One class -> one owning module. Duplicate class claims are rejected.
- Collections of features sharing state belong in one module/class (Network owns interfaces,
  Wi-Fi, routing/DNS, firewall and diagnostics pages).
- Cross-class effects are coordinated by a plan that names each class/module transaction; one
  module does not silently edit another module's files.
- A module must use the authoritative service/protocol for its domain (e.g. `netd`, `svcd`, `pf`)
  rather than writing config files behind those services' backs.

## 5. Privilege and sandbox

Installing a module package does not grant root or broad capabilities. The manifest declares what
it needs; `raven-auth`/control-plane policy grants at most the declared capability to the module
service, and every user/agent apply is authorised separately. Modules run under least-privilege
accounts/capabilities; a module with no write capability cannot mutate state even if its process
is compromised.

## 6. Building and testing modules

- Modules are built against the pinned RavenBSD toolchain and speak the protocol; they do not
  need to match the frontend's Rust version.
- A module owns unit tests for domain validation/planning, host tests with a temporary state
  backend, and protocol golden tests against `raven-setup` schemas.
- Test fixtures must exercise refusal/insufficient privilege, stale revision, partial apply and
  rollback, not only happy paths.

## 7. First modules

Initial class/module inventory:

| Category | Class / module | Pages |
|---|---|---|
| Network | `network` / `raven-module-network` | overview, interfaces, wifi, routing_dns, firewall, diagnostics |
| System | `users` / `raven-module-users` | accounts, groups, authentication/autologin |
| System | `services` / `raven-module-services` | list, status, enable/disable, start/stop/restart, logs |
| System | `time` / `raven-module-time` | timezone/NTP/clock status |
| System | `storage` / `raven-module-storage` | mounts, filesystems, UFS/block devices |
| System | `logging` / `raven-module-logging` | logger/services |
| System | `appearance` / `raven-module-theme` | palette/theme selection/preview/apply |

Future add-ons (Wi-Fi extensions, printers, etc.) are pages or classes only when they have their
own authoritative state; they do not split a shared class into competing owners.
