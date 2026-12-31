# Track architecture

Track owns the meaning of an issue. A caller can ask to start work, clear a field, or
link two issues without knowing how a particular tracker represents those operations.
Equivalent commands and plans must produce the same change on the same project.

The [workspace](../Cargo.toml) enforces the boundary between the portable core
and the host. The [implementation plan](design/531-architecture-implementation.md)
records how to check the boundary and verify compatibility.

## Dependency direction

Each arrow represents a Cargo dependency.

```text
agent-harness ──► track [CLI, adapters] ──► track-core [app, ports, domain]
```

At runtime the CLI selects an adapter, builds an `AppContext` and calls a service.
The service calls the injected implementation through a port. The core defines the
port, so it can be compiled and tested without a concrete tracker.

| Responsibility | Owner | Examples |
| --- | --- | --- |
| Define portable data and invariants | `track_core::domain` | `WorkItem`, `ProjectSchema`, `Patch<T>`, `RelationKind`, `DomainError` |
| Define what integrations can do | `track_core::ports` | `Backend`, `CorePort`, optional ports, capabilities, storage interfaces |
| Prepare and execute requests | `track_core::app` | Schema lookup, validation, transitions, search, plan preflight, checkpoints and verification |
| Select and connect implementations | `track` startup and configuration | Backend registration, credentials, endpoint, cache scope, workflow pack and journal path |
| Read input and present results | `track` commands and output | Flags, stdin, text, JSONL, warnings and exit codes |
| Translate and perform I/O | `track` adapters | Native field names and IDs, REST, GraphQL, Git, TLS, disk storage and test doubles |
| Evaluate offline scenarios | `agent-harness` | Run scenarios against the mock-enabled CLI and evaluate recorded calls |

Keep the provider adapters in `track` while they share HTTP, TLS and test infrastructure.
A separate crate per adapter becomes useful if providers need independent dependencies,
builds or distribution. [Host re-exports](../crates/track/src/lib.rs)
preserve the `track::domain`, `track::ports` and `track::app` import paths.

## Canonical model

A canonical model preserves both the portable meaning and the native detail a user
needs to act on an issue.

| Concept | Contract |
| --- | --- |
| Identity | `WorkItem.id` is opaque. `key` is the address a user can pass back to Track. Keep project scope with it. |
| Content | Use `title` and Markdown `body`. Flag lossy projections with `body_lossy` and preserve native formatting when appending. |
| Workflow | Keep the native `status.name` alongside a portable `status.stage`. Use the project and issue kind to select valid defaults and transitions. |
| Extra fields | Keep typed, named values in `attributes`. Preserve unknown values through the JSON representation. Respect actual custom fields when an alias would shadow one. |
| Edits | For `Patch<T>`, omission leaves the field unchanged, `null` clears it and a value sets it. Preserve explicit collection operations and expected versions. |
| Relationships | Interpret the kind from the source's perspective. `A blocks B` and `B blocked_by A` describe the same edge. Preserve custom link names where supported. |
| Queries | Check structured `FilterSpec` predicates against `FilterCaps`. Keep native query strings explicit. Report unsupported predicates rather than silently broadening a search. |
| Results | Services return typed values, warnings and domain errors. Presenters preserve command-specific output envelopes and stable error codes. |

For example, two projects can call their active state “Building” and “In Progress”.
Both map to `in_progress`. The adapter supplies the schema and native values. The
service resolves the requested stage for the project and kind. A read returns the
original name and the same normalized stage in either project.

## Where differences belong

- **Backend selection** belongs in startup, configuration and registration. An
  identifier is useful for cache isolation and diagnostics. Branching on it to
  change what an issue operation means couples shared code to a provider.
- **Project differences** belong in `ProjectSchema`, including state names, field
  definitions, allowed values and transition defaults. A partial schema must retain
  its validation behavior.
- **Feature differences** belong in capabilities and optional ports. Every adapter
  implements `Backend` and `CorePort`. A tracker without a wiki can omit
  `KnowledgePort`. An adapter with a graph can still support only a subset of kinds.
- **Provider conventions** belong in adapters. Supply legacy alias mappings,
  priority spellings, native query warnings and default templates as data or narrow
  operations through a core-defined interface. Offline template discovery must work
  without credentials or a network client.
- **Shared choices** belong in services. Examples include rejecting conflicting
  edits, selecting a default status and merging workflow packs, cached server
  templates and defaults in that order. Keep the same rules across entry points.

For a project-scoped write, the service uses a plan-local hint or the project
in a readable issue key. For an opaque ID, including a pair of numbers,
Track reads the issue to obtain its project. Only a project-independent schema
can rely on the configured default in this case. A failed lookup stops the write.
Before turning a named assignment into a transition, the service confirms
the field role against the current project schema once per command.

## How provider policies enter the core

| Decision | Contract |
| --- | --- |
| Named assignments | `Backend::issue_policy` supplies aliases, write restrictions and assignment cardinality. The service resolves actual field names with `ProjectSchema` and rejects duplicate destinations, including a set and a clear of the same field. |
| Workflow | Native fields take precedence over workflow aliases when the adapter supports named states. The same primary field is used for transitions and history. Secondary state edits are attribute patches. |
| Write preparation | `Backend::canonical_priority` normalizes values before validation. `check_assignee_count` and `validate_patch_target` can consult native metadata before a transition. Services retain the prepared patch for execution and verification. |
| Relationship direction | `GraphPort::relation_aliases` supplies historical spellings. The resolved kind must be advertised in `Capabilities::relation_kinds` or be custom on a graph that accepts custom names. |
| Search | `FilterCaps` separates filtering from sorting. `Backend::native_query_warnings` provides diagnostics for the presenter. `TemplateSources` combines a workflow pack, cached templates and adapter defaults, in that order. Both offline registration and the online adapter use the same overrides. |
| Persistence | The host binds a specific path to `FsResumeJournal`. The plan service accepts an optional `ResumeJournalPort` and owns checkpoint order and validation. |

## One operation through two entry points

These requests have the same intent on any tracker that supports blocking links.

```sh
track issue link DEMO-1 DEMO-2 -t blocks
```

Save the equivalent plan as `link.json`. Preview it with `track apply link.json --dry-run`.

```json
{
  "version": 3,
  "operations": [
    { "op": "link", "from": "DEMO-1", "kind": "blocks", "to": "DEMO-2" }
  ]
}
```

1. Parse the input and retain any legacy spelling until the selected adapter's
   compatibility rules are available. Canonical spellings always have a fixed direction.
2. Resolve the input once in a shared service. Check the resulting kind against
   graph support before executing. For plans, check all statically knowable
   capabilities and reference order before the first write.
3. Use the same prepared operation for validation, dry run, sequential execution
   and atomic execution where available. A dry run can read metadata and must
   issue zero remote mutations.
4. Translate source, direction and target to native IDs in the adapter. Verify the
   emitted payload or resulting edge in tests. A successful exit alone cannot prove direction.

This distinction matters for historical aliases. Linear used `depends` to mean the
source depends on the target. Converting that string to `Blocks` during generic
plan parsing discards information the adapter needs. Preserve historical meaning
at the input boundary and emit canonical kinds. Prefer `blocks` and `blocked_by`
in new [plans](../agent-skills/references/apply.md).

## Persistence and recovery

Services decide **what** to checkpoint. Host adapters handle paths, permissions and
atomic writes. Use `ResumeJournalPort` for the journal and `MetadataCachePort` for cache data.
Keep disposable metadata separate from execution records.

Bind a resume journal to the plan version and original bytes. Save the new key
before any follow-up writes in a multi-step create. A retry reuses that key and
skips completed operations. Surface an incompatible journal or a failed checkpoint
explicitly so the caller can reconcile remote state before retrying.

The plan result records the failed operation’s `error_code` separately from
the command’s exit status. For example, a stale version remains a `conflict`
even after another operation has succeeded. The plan as a whole can then
report partial completion. A failed checkpoint needs reconciliation before retry.

### Rust callers migrating from the early v3 branch

The host re-exports the core modules. Code constructing `PlanExecOpts` now
passes `journal: None` or a borrowed `ResumeJournalPort` instead of a filesystem
path. The CLI provides the filesystem adapter. Embedders supply a store when
using resume. A `PlanOpOutcome` literal needs `error_code: None` on success and
`Some(error.error_code())` on failure. Consumers of JSONL should allow this
optional field on failed results. A missing field remains valid in older journals.

Adapters that construct `FilterCaps` explicitly must set `priority_sort` independently
of `priorities`. Older serialized capabilities default to no priority sorting.

## Adding a backend

1. Register the backend and its configuration using the [README checklist](../README.md#adding-a-backend).
2. Map reads into the canonical model. Supply schemas, capabilities and defaults.
   Implement writes and translate native errors through the same ports.
3. Run reusable behavior tests with a recording adapter and provider tests with
   `MockHttp`. Cover direct commands and equivalent plans, unsupported operations,
   field clearing, dry runs, payload direction and read-back.
4. Review the diff. An integration using existing features should require changes
   only to registration, configuration, the adapter, tests and documentation.
   If a genuinely new concept appears, define its portable contract and unsupported
   behavior first.

Two complementary suites cover this boundary.

- [Command contracts](../crates/track/tests/contracts/suite.rs) run the normal
  parser, dispatcher, services and JSONL presenter with a recording backend.
  The [driver](../crates/track/tests/contracts/driver.rs) creates isolated output
  and journal files. To exercise another backend with this capability set,
  supply a `Contract` and a `Probe` and register the fixture in
  [the test module](../crates/track/tests/contracts/mod.rs).
- [Adapter contracts](../crates/track/tests/backend_contracts.rs) use local
  [HTTP fixtures](../crates/track/tests/common/provider_wire.rs) to compare
  direct commands with plans for all five production integrations. The
  requests, write counts, read-backs and rejected operations are checked.
  Separate provider regressions cover native features and failure paths.

The [fictional tracker](../crates/track/tests/contracts/kiln.rs) maps
`Building` and `Shipped` to `in_progress` and `done`. It implements a subset
of links and has no wiki. Its addition changed only test code. See the
[implementation record](design/531-architecture-implementation.md#implementation-record)
for the comparison. A production integration still needs authentication, configuration,
transport, pagination, error translation and documentation.
