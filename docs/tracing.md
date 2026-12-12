# Cross-process tracing: id, span and correlation

SPDX-License-Identifier: BSD-3-Clause
Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

For the native kernel request-capture CLI and offline reports, see
[Native request capture](dtrace-capture.md). The older span model below is a separate API.

Status: OBSERVED (implements the pure core of `architecture/kernel-next/06-observability.md`
R-OBS-6..7 and R-OBS-11). This file describes `crates/raven-trace-core`; stamping `trace_id` on a
wire header and the kernel propagation are Q3.

## 1. What this is

Cross-process tracing is the differentiator: one request, one id, from a client syscall through the
kernel router into `vfsd`, `fsd-ufs` and `blockd`, and back. `raven-trace-core` is the pure policy
half of that story: the id, the span tree, the sampling decision, the client/server correlation and
the bounds. It has no protocol field, no syscall number and no kernel dependency; those are Q3.

## 2. The id (`R-OBS-7`)

`TraceId` is 64 bits laid out `boot_nonce:16 | cpu:8 | counter:40`. Zero means "not traced".
`TraceIdGen` produces them monotonically per boot/CPU and never emits zero (the counter wraps to 1,
not 0). `SpanId` is a per-registry span identifier; zero is "no span".

## 3. Sampling

`Sampling` is `Never`, `Always`, or `Every(n)`. `decide` is a pure function of the `TraceId`, so
every span of a trace — which shares the id — observes the same decision with no shared state and
no allocation. The decision is decided once at the trace root and inherited by children.

## 4. Spans and lifetime

A `Trace` is a bounded registry of spans. A span is *open* or *closed*:

| State | Allowed | Forbidden |
|---|---|---|
| open | `record`, `open_child` under it | — |
| closed | (terminal) | `record`, `open_child` under it, second `close` |

Closing a span severs its parent links: a closed span reports no local `parent` and no
`remote_parent`, so it holds no reference to its parent and the parent can be reclaimed. A child can
only be opened under an *open* parent. Spans are never removed, so a closed span's records stay
readable until the registry is dropped.

## 5. Correlation of client/server transitions (`R-OBS-6`)

`TraceContext { trace_id, span_id, sampled }` is the value that crosses a process boundary:

* A client starts a new trace: `generator.next_id()` → `TraceContext::new(id, SpanId::NONE, sampler.decide(id))`.
* The kernel stamps `trace_id` on the call; the server thread's current `trace_id` becomes the
  caller's for the duration of the call.
* The server calls `Trace::adopt(caller_context)`: the new span gets the caller's `trace_id` and
  sampling decision, and the caller's `span_id` becomes its *remote parent*. Records from the
  client, the kernel and the server therefore share one `trace_id` — the join key — with no
  per-subsystem plumbing.

## 6. Bounds

`Limits { max_spans, max_records }` (defaults 1024 and 64; clamped to `1..=4096`). A span's record
list is bounded: when full, the oldest record is dropped and the span's drop count advances (the
dtrace ring policy). The registry is bounded: `adopt`/`open_child` fail with `TooManySpans` when
full.

## 7. No-alloc fast path when disabled (`R-OBS-11`)

`Tracer` wraps a `Trace` with an enable flag. When tracing is disabled — the flag is off, or the
incoming `TraceContext` has a zero `trace_id` — every operation returns `None`/`false` *before*
touching the registry, so the disabled path allocates nothing. This is the pure form of the
zero-cost-when-disabled branch; the kernel enable word and probe-site patching are later tickets.

## 8. Exhaustive model

The test `exhaustive_span_lifetime_preserves_no_parent_after_close` explores the reachable
transition system of a registry with 3 spans and 2 records per span, applying every enabled
operation (adopt of four contexts, open_child/close/record over four candidate ids) from every
state, deduplicating states and bounded to 8 transitions per path. At every state it checks:
spans and records are bounded; no span has a zero trace id; and no closed span retains a parent or
remote parent. The state/transition counts are printed by the test.

## 9. Wire field (`raven-proto-trace`, Q3)

The one value that crosses the kernel boundary is the 64-bit `trace_id`; `span_id` and the sampling
decision are process-local and are not on the wire.

| Property | Value |
|---|---|
| Field | `trace_id: u64`, little-endian |
| Encoded length | 8 bytes (fixed, always present) |
| "not traced" | `0` (`raven_proto_trace::UNTRACED`) |
| Native `MsgHeader` offset | 16 (`txid`@0, `ordinal`@8, `flags`@12, `trace_id`@16) — `R-IPC-4` |
| Scheme packet | `trace_id: u64` at offset 520 (`PACKET_SIZE` = 528); stamped from the caller thread on request, echoed on reply |

`crates/raven-proto-trace` is the pure codec: `parse`/`parse_exact`/`encode`/`format` with a typed
`TraceError` (`TooShort`, `TrailingBytes`) and no allocation and no panic. A zero field is *missing*
(`is_untraced` → the receiver starts a new trace); a too-short field is *malformed* and is dropped
and counted by the caller, never a fault.

### Bounded overhead when disabled

The field is fixed-size and always present, so a disabled consumer pays exactly one predicted branch
(compare the id against zero) plus an 8-byte copy — no allocation, no variable-length decode, no
registry touch. Propagation is otherwise unchanged: the kernel stamps and copies the field; the
server's current `trace_id` becomes the caller's for the call (`R-OBS-6`).

### ABI the kernel integration will need (reviewer-owned, not edited here)

* `TRACE_SET` (`R-OBS-6`): an unprivileged syscall to set the calling thread's current `trace_id`;
  the number is unassigned and must be added to `crates/raven-abi/src/syscall.rs`. The propagation
  wiring is complete (stamp on request, echo on reply) and dormant until this lands: without
  `TRACE_SET` every thread's `trace_id` is zero, so no user-space path can observe a non-zero id.
* The scheme-packet `trace_id` field and its propagation are landed in `kernel/src/ipc/` (this
  ticket).

## 10. W3C `traceparent` conformance (Q3a)

For external propagation the codec also parses/formats the W3C Trace Context `traceparent` (version
00) text form (`crates/raven-proto-trace::traceparent`):

```text
traceparent = "00" "-" trace-id "-" parent-id "-" trace-flags
trace-id    = 32HEXDIGLC   ; 16 bytes, not all zero
parent-id   = 16HEXDIGLC   ; 8 bytes, not all zero
trace-flags = 2HEXDIGLC    ; bit 0 = sampled, other bits reserved/ignored
```

Accepted grammar and limits:

* Exactly 55 bytes; fields separated by `-` at offsets 2, 35 and 52.
* Strict lowercase hex (`HEXDIGLC`); uppercase is rejected as `NonHex`.
* Version must be `00`; a non-zero version is `UnsupportedVersion`.
* `trace_id`/`parent_id` must not be all zero (`ZeroTraceId`/`ZeroParentId`).
* Malformed input returns a typed `TraceparentError` (`BadLength`, `BadSeparator`, `NonHex`,
  `UnsupportedVersion`, `ZeroTraceId`, `ZeroParentId`) — no panic, no allocation.

Covered by W3C conformance vectors (valid/edge ids, sampled flag, uppercase, wrong length, non-hex,
trailing bytes, empty, oversized), an exhaustive version-field sweep, a randomized fuzz and a
format/parse round-trip property in `traceparent_ut.rs`.

## 11. Cross-process span sink (`SpanRing`, Q4a)

The one-reader span ring a `trace` command will read the demo spans from. A versioned header
(magic, version, capacity, record size, producer count) plus fixed-size records over
caller-supplied storage; producers reserve slots with a lock-free increment of the reserve cursor,
write their record (a seqlock generation publishes it), and advance the commit cursor in slot
order. One reader iterates the committed prefix.

* Record: trace id, span id, parent span id, pid, monotonic timestamp, kind, opcode/status and a
  per-producer sequence (plus the seqlock generation).
* Overwrite is explicit: a reader that falls behind detects a gap (`commit - cursor > capacity`)
  and skips, instead of returning a torn or stale record.
* A reserved-but-not-finished slot is a torn record (`RingError::Torn`).
* No allocation on the record path; `TraceSink` records only when enabled, and `Tracer::emit_sink`
  writes nothing when tracing is disabled.

Host tests: wrap, gap detection, torn rejection, capacity bounds, interleaved reserve/write/publish
commit order, a deterministic randomized model (no lost/duplicated record, monotonic per-producer
sequence) and a 4-producer × 100,000-record volume run.

## 12. Safe sink attach (`raven_rt::trace`, Q4d)

`raven_rt::trace` turns the Q4a sink into a safe per-process producer handle. A server needs no
`unsafe` block and no direct `raven-trace-core` dependency to record spans.

| Item | Value |
|---|---|
| Sink handle | `raven_rt::trace::SINK_HANDLE` = 3 |
| Address | `0x3000_0000` |
| Capacity | 64 records |
| Producers | 4 |
| Attach | `Sink::attach(handle, producer)` |
| Queries | `enabled()`, `emit(Span)` |

`attach` maps the transferred memory object once at the fixed address, initialises the ring header
when the page is still zero-filled, and validates it through `SpanRing::new`. A mapping or header
failure returns a disabled sink: `enabled()` is false and `emit` is a no-op. The only `unsafe`
block is the mapping/header split inside `userland/rt/src/trace.rs`, with a SAFETY comment; callers
stay safe. `emit` records any valid span, including a zero trace id (the Q4b fixture's untraced
proof); a probe that wants only traced traffic checks the id at the call site. The disabled path
allocates nothing.

### Spawn/transfer requirement (what Q4c still needs)

The launcher must:

1. create the sink memory object and call `Sink::attach` once to initialise the header;
2. transfer that object to every producer as handle 3 before its first thread starts;
3. keep the address fixed so `userland/bin/trace` reads the same header and records.

The trace-demo fixture does this already (the controller attaches, then transfers handle 3 to the
server and the `trace` command). Production `init`/`svcd` grants only manifest handles
(`userland/init/src/grants.rs`), so a normal boot has no sink; Q4c still needs a launcher grant or a
fixture-only transfer decision.
