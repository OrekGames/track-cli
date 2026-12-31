# PR #531 implementation plan

**Status** — implemented on the PR branch. The baseline was [PR #531 at 4e4662d](https://github.com/OrekGames/track-cli/tree/4e4662d)
against [v2.0.1 at 0390385](https://github.com/OrekGames/track-cli/tree/0390385).
See the [architecture guide](../architecture.md) for current ownership. Task paths
describe the starting tree. After extraction, `domain/`, `ports/` and `app/`
live under `crates/track-core/src/` and the host remains in `crates/track/src/`.

| Milestone | Deliverable | Decision |
| --- | --- | --- |
| 1. Before merging #531 | Consistent writes, provider policies behind interfaces, migration guidance and validation | Release the PR only when the compatibility checks pass |
| 2. Separate extraction commits | A dependency boundary around the domain, ports and services | Keep host features and public import paths working |
| 3. Extension exercise | Reusable contract suite and a fictional adapter | Prove an existing operation needs no shared provider branch |

## Implementation record

The checklist tracks outcomes. The handoff table preserves the original plan.
We integrated the three milestones as separate commits on #531. Independent
work overlapped, and review findings received separate regression fixes.

| Area | Evidence |
| --- | --- |
| Shared behavior | The direct and plan paths use the same write preparation, graph aliases and capabilities. [Migration examples](../../README.md#migrating-apply-plans) cover the v2 to v3 change. |
| Extraction | `250f22e` moved domain and ports. `64be21d` injected the journal. `0ecd106` moved the application services. The standalone core tests build without CLI or tracker dependencies. |
| Review findings | Opaque keys resolve the owning project. Named workflow roles use current metadata. YouTrack preserves native custom field types and the primary workflow across field reordering. Failed plan operations preserve their error category. |
| Contract freeze | `6fe8617` includes the [command suite](../../crates/track/tests/contracts/suite.rs), the [production adapter matrix](../../crates/track/tests/backend_contracts.rs) and registration checks. |
| Extension | [Compare the frozen suite with the fictional adapter](https://github.com/OrekGames/track-cli/compare/6fe8617...1faaa38). The extension changes only the test implementation, fixtures and registration. The shared tests, CLI, services, domain and ports stay unchanged. |

The extension demonstrates reuse of the existing capabilities. It does not
measure the cost of a new transport, authentication scheme or domain concept.
The [backend checklist](../../README.md#adding-a-backend) separates those steps.

The release workflow can publish on a push to `main`. Review the validation results
on [#531](https://github.com/OrekGames/track-cli/pull/531) before merging.

### Validation

The [tested implementation](https://github.com/OrekGames/track-cli/tree/c6d205f)
passed the following checks on Linux. Counts for subsets overlap with the workspace.

| Check | Result |
| --- | --- |
| Workspace with all features | 890 passed, 151 opt-in tests excluded from this run |
| Standalone core and mock-free host library | 68 and 229 passed |
| Seven integration suites with the mock feature disabled | 94 passed |
| Formatting, strict Clippy in both feature configurations, rustdoc and release build | Passed |
| Frozen command contracts plus the fictional extension | 14 passed. The mock-free CLI rejected all test-only backend names. |
| Compatibility | Compared v2.0.1 and v3 CLI requests and results, including relationship direction, previews, migration examples and retry behavior. |
| Selected live integration tests | 96 passed with zero skips. YouTrack 16, Jira 37, Linear 6, GitHub 20, GitLab 17. |

Live validation uncovered missing GitHub templates, a changed date cutoff
and incorrect project lookup for native numeric issue IDs. Regression tests now
cover [template discovery and search](../../crates/track/tests/workflow_integration_tests.rs)
and [validated native-ID edits](../../crates/track/tests/youtrack_regressions.rs).
A separate [recovery test](../../crates/track-core/src/app/plan.rs) checks
completed operation statuses and target keys.
A simulated failure between create and link verified v3 journal compatibility
across the extraction in both directions, with a single create.

The release CLI also ran against all five services. We checked relationship
direction at both endpoints, compared supported operations with v2.0.1 and
verified test record cleanup independently. The server rejected the v2 YouTrack
`recent` template. The equivalent native date range returned the same ordered
keys as the v3 template.

The remaining 55 opt-in tests were excluded. Some require a specific writable
project, change shared settings or leave records behind. We exercised supported
writes on disposable records and used isolated fixtures for GitHub and GitLab
wiki writes and GitLab uploads. No compatibility blocker remains on the paths
exercised. Check platform results on [#531](https://github.com/OrekGames/track-cli/pull/531)
before merging and publishing a release.

## Delegation and handoffs

One lead integrates the changes, owns the checklist and reviews cross-cutting
contracts. Give each subagent one task ID, its prerequisites, the assigned paths
and the acceptance cases below. Run parallel tasks only after their common base
is integrated. Use isolated worktrees or disjoint files. When both tasks need
the same file, hand it to the next owner after the first task lands.

| Start after | Assign | Handoff |
| --- | --- | --- |
| Current head | A baseline | Pin the revisions and identify the current failures |
| A | B regression and H migration docs in parallel | B gives C a failing test. H checks examples again after C. |
| B | C relation fix, then D shared interfaces | Integrate the link fix and publish a compiling base for E–G |
| D | E issue operations, F search, G adapter policies in parallel | G can split by provider. Return focused tests and any gaps to I. |
| E, F and G | I integration | Review the combined diff and attach test evidence |
| H and I | J release review | Record remaining blockers before deciding on #531 |
| J | K domain and ports, then L journal storage, then M services | Verify each move independently |
| M | N contract suite, then O fictional adapter, then P independent review | Compare the extension diff with the frozen suite |

Use the following handoff for each task.

> Implement task **[ID]** from this plan on **[base revision]**. Read its prerequisites
> and the architecture guide. Edit only the assigned files. If a shared contract
> needs to change, give the lead the proposed signature and affected callers.
> Return the diff, commands run, failing case where applicable, result afterward,
> and remaining risks. Use local fixtures. The lead coordinates any live validation.

Keep each task independently reviewable. Record the tested revision, including
any failed or skipped checks. Treat a green test run as evidence for the paths
it exercised. Never include credentials or private tracker responses in fixtures.

## Milestone 1 — preserve meaning across entry points

### A. Establish the baseline · lead

- [x] Record the current head and run the [offline checks](#offline-checks).
  Inventory provider decisions in `commands/issue.rs`, `app/items.rs`, `app/search.rs`
  and `app/context.rs`. Separate behavior from registration, diagnostics and cache identity.
- [x] Compare affected paths with v2 using identical fixture responses and equivalent
  versioned inputs. Save expected native requests and public results in test cases.
  Keep intentional v3 format changes separate from behavioral regressions.
- [x] Assign B and H in parallel. Hold shared Rust edits until B demonstrates the failure.

### B. Reproduce the wrong link direction · regression agent

**Own** `crates/track/tests/linear_regressions.rs` and `crates/track/tests/apply_integration_tests.rs`.
Extend the existing `MockHttp` fixture and mutation recorder. The current Linear
direction test exercises only the direct command. Use fresh server state per case.

- [x] Compare `issue link LAB-1 LAB-2 -t <kind>` with a v3 `link` operation using
  `from`, `to` and `kind`. For the v2 comparison use a v1 plan with `source`,
  `target` and `type`. Both v2 paths agreed. On the PR baseline both v3 paths
  return success even where the outgoing IDs disagree.
- [x] Assert exactly one relationship mutation, its type and both endpoint IDs.
  The table shows default Linear mappings. A is `LAB-1` and B is `LAB-2`.

| Input | Expected on both paths | Observed v3 plan at baseline |
| --- | --- | --- |
| `depends` | B blocks A | A blocks B |
| `required` | A blocks B | B blocks A |
| `blocks` | A blocks B | A blocks B |
| `blocked_by` | B blocks A | B blocks A |

- [x] Add `depend`, `dep`, case and whitespace variants, configured link mappings,
  a custom name and the omitted `relates_to` default. Assert no mutations on
  `apply --dry-run` or for a plan containing a valid first operation followed
  by a statically unsupported link. Include a non-Linear control.
- [x] Run the two targets below. Hand C the failing assertions and passing controls.
  Integrate the red tests together with C's fix.

```sh
cargo test -p track --test linear_regressions
cargo test -p track --test apply_integration_tests
```

### C. Resolve links once · graph agent

**Own** `domain/{graph,plan}.rs`, `ports/mod.rs`, `app/{mod,plan}.rs`, the link handler in
`commands/issue.rs`, and the relevant graph adapter mappings. Depends on B.

- [x] Keep the original spelling at the plan input boundary. Today
  `RelationKind::from_str` collapses aliases during deserialization, while the CLI
  has a separate Linear branch. Preserve strict JSON parsing, defaults, the
  public canonical representation and checksums of the original plan bytes.
- [x] Add one shared resolution path. Canonical directions are fixed. Resolve
  historical aliases with adapter-supplied mappings before falling back to
  custom names. Retain user mapping precedence. Reject unresolved ambiguity
  before writing. Keep native ID ordering inside the adapter.
- [x] Pass the resolved operation through capability checks and the same prepared
  value into sequential execution and `ResolvedPlanOp` for `BatchPort`. Cover
  local refs, dry run and a recording batch implementation. Remove the CLI's
  Linear branch. Re-run B plus domain parsing and graph tests.
- [x] Hand D the canonical input and output contract. All B cases must pass
  without changing expected IDs to match the implementation.

### D. Agree on the shared interfaces · lead

**Own** `ports/`, `domain/`, `app/mod.rs`, `adapters/mod.rs`, `commands/mod.rs` and
startup wiring in `entrypoint.rs`. Depends on C. Finish these edits before E–G.

- [x] Write down which decisions use existing `ProjectSchema`, `Capabilities`,
  `FilterCaps` and optional ports. Add narrow typed data or methods only for
  missing behavior. Specify field aliases and conflicts, supported core writes,
  priority normalization, secondary state handling, query warnings and defaults.
- [x] Make offline defaults available from registration without constructing an
  authenticated client. Define inputs and return types for E–G, including how
  warnings reach the presenter. Provide safe generic defaults for mocks.
- [x] Keep any new serialized schema data backward compatible with existing cache
  entries, or explicitly handle cache invalidation. Test an old snapshot.
  Publish a compiling base and exact signatures to the three owners.

### E. Unify edits and transitions · issue agent

**Own** `commands/issue.rs`, `app/items.rs`, `app/lookup.rs` and the item preparation
calls in `app/plan.rs`. Add cases to `crates/track/tests/apply_integration_tests.rs`
and `verification_integration_tests.rs`. Depends on D.

- [x] Leave flag and field-pair syntax in the command. Move validation and
  preparation into shared services used by direct and plan writes. Preserve
  omission, clear, set, label deltas, duplicate detection and optimistic versions.
- [x] Resolve `start` and `complete` via schema and transition data. Handle
  primary and secondary state fields and mixed-project conflicts. Remove the
  provider check in history filtering while preserving native field names.
- [x] Call the warning interface from the search handler in this file as agreed
  with F. Keep presentation in the CLI. Compare actual writes, validation modes,
  strict dry runs and partial failures. A rejected update must leave status intact.

### F. Make search and discovery agree · search agent

**Own** `app/{search,context}.rs`, `commands/workflow.rs` and
`crates/track/tests/workflow_integration_tests.rs`. Depends on D.

- [x] Replace the GitLab branch in `builtin_templates_for` with data supplied by
  registration. Share one merge rule across search, context and offline workflow
  discovery. Preserve pack → cached server → default precedence, Unicode
  case-insensitive matching and the displayed source.
- [x] Route native query warnings through the shared interface to E. Verify
  unsupported structured filters fail without dropping predicates. Cover
  `recent`, `high_priority`, `no_assignee`, template shadowing, pagination and
  discovery with no credentials or network.

### G. Supply provider policies · adapter agents

**Own** one `adapters/<provider>/` directory and its corresponding
`crates/track/tests/<provider>_regressions.rs`. For GitHub use
`adapters/github/tests.rs`. Depends on D. Assign providers independently as
slots allow. Keep shared trait and command changes with D and E.

| Provider | Compatibility cases to prove with local requests |
| --- | --- |
| YouTrack | Native primary state, secondary state edits, history aliases, assignment and project-specific priorities |
| Jira | A custom `Stage` wins over the alias, issue type aliases, labels and assignments, transitions and rich-text append |
| Linear | Priority and label aliases, unsupported type writes, mapping overrides and B's directional controls |
| GitHub | Reject unsupported type and priority writes, preserve labels and sub-issue direction, resume multi-step creation |
| GitLab | Preserve native query warnings and defaults, reject unsupported type and priority writes, preserve existing labels on edits |

- [x] Assert the canonical result and the exact payload on success. For invalid
  operations assert the error category and zero mutations. Demonstrate that
  unchanged fields survive edits. Return any missing policy case to the lead.

### H. Document the upgrade · migration agent

**Own** the upgrade section in `README.md`, `agent-skills/references/{apply,issues,json}.md`,
link help in `cli.rs` and affected pages in `website/src/content/docs/`. Start after A,
finalize after C.

- [x] Compare actual v2 and v3 output for get, search, inspect and mutations.
  Show how scripts should migrate `id_readable` to `key` and `summary` to
  `title` where applicable. Include JSONL record boundaries, error output and
  any changes to projections. Keep intentional differences explicit.
- [x] Show equivalent v1 and v3 plans, including B's canonical link spellings.
  Update `issue link --help` so it does not imply `depends` always means `blocks`.
  Explain how to finish or reconcile a partial v2 run before switching versions.
  A v1 journal cannot resume a v3 plan. Changing a version field or replaying
  completed creates can duplicate data.
- [x] Check every new example with synthetic records, including rejection of old
  versions. Give I the input fixtures and expected results.

### I. Integrate and verify · lead and independent reviewer

**Own** remaining integration edits, cross-provider tests and evidence. Depends
on E–G. Merge one task at a time. Re-run the relevant provider tests after
each merge and the full matrix on the combined tree.

- [x] Compare CLI and plan results for create, patch, transition, comment and
  link where supported. Assert the normalized values, native mutation count
  and payload, ordered endpoints, and failure category. Check clear versus
  omitted fields, explicit defaults, unsupported operations and no-write paths.
- [x] Run the [offline checks](#offline-checks). Review all provider comparisons
  and direct adapter imports remaining in shared handlers and services. A name
  displayed in an error is fine. A name selecting workflow behavior fails review.
- [x] Rebuild the release CLI without mocks. For authorized live checks, use the
  [live validation procedure](#live-validation). Include a Linear link created
  by each path and inspect the actual dependency from both endpoints.
- [x] Have a reviewer who did not implement the fix inspect the raw outbound
  requests and release binary results. Report untested paths separately.

### J. Decide whether to release · lead

- [x] Review H and I together. Keep #531 open if a wrong write, silently ignored
  filter, duplicated create or unexplained compatibility failure remains. Record
  the relevant regression tests, platform results, live coverage and cleanup.
- [x] Check [the release workflow](../../.github/workflows/release.yml) before
  merging. A push to `main` can create or move the version tag and publish the
  release if it does not exist. Confirm release readiness or separate that
  trigger from the merge decision.
- [x] Keep the extraction in focused commits so a mechanical move can be
  reverted independently of behavioral fixes.

## Milestone 2 — enforce the Rust dependency boundary

### K. Extract domain and ports · crate agent

**Own** the workspace and crate manifests, lockfile, `crates/track-core/`,
`domain/`, `ports/` and `lib.rs`. Start from the integrated milestone 1 revision.

- [x] Add workspace member `crates/track-core` with the same Rust edition.
  Preserve the workspace default member, binary names and mock feature behavior.
  Start with the existing workspace versions of Chrono, Serde, serde_json and
  thiserror. Move domain and ports with their tests in one mechanical change.
- [x] Add a path dependency from `track` and re-export the modules under their
  existing paths. Keep the harness dependent on the mock-enabled `track`.
  Regenerate only the required lockfile entries. Check callers and rustdoc links.
- [x] Run core tests, workspace checks and the release build. Inspect the
  dependency tree for accidental CLI, HTTP, TLS, real provider or host dependencies.
  Keep K separate from changes to application behavior.

### L. Invert journal storage · persistence agent

**Own** a journal interface under `crates/track-core/src/ports/`,
`app/plan.rs`, `commands/apply.rs`, a filesystem adapter and the corresponding
tests. Depends on K. Coordinate adapter module registration with the lead.

- [x] Replace service calls to `std::fs` and `crate::fsutil::atomic_write` with a
  small load/save interface. Bind the path in the host. Inject an optional store
  and use an in-memory implementation for service tests. Keep version, checksum,
  refs, completed results and pending-create decisions in the service.
- [x] Preserve the journal format, private file permissions and durable atomic
  replacement. A missing journal starts fresh. A corrupt file, wrong version,
  changed plan or I/O error must surface before unsafe replay.
- [x] Inject a failure after create but before follow-up writes. Verify the key
  is checkpointed, retry makes no second create and completed operations stay
  skipped. Test a failed checkpoint separately. Preserve delete safeguards,
  dry-run behavior and batch eligibility when resuming.
- [x] Run the apply integration suite and the provider resume regressions. Confirm
  no journal file appears without `--resume`.

### M. Move the application services · crate agent and lead

**Own** `app/`, `crates/track-core/src/app/`, `lib.rs`, host callers, test locations,
CI checks and the workspace overview. Depends on L. Freeze edits in moving files.

- [x] Replace concrete cache and mock dependencies in service unit tests with
  in-memory port implementations. Keep filesystem, `MockHttp` and feature-gated
  mock scenarios in `track` integration tests. Preserve test coverage while moving it.
- [x] Audit visibility of helpers used by commands, especially
  `builtin_templates_for` and `resolve_target_schema_key` if still present after
  milestone 1. Expose small service operations where needed. Keep internal
  lookup state and prepared mutations private.
- [x] Move services into `track-core`, re-export `track::app`, and check the
  dependency tree again. Run the core suite independently, the workspace with
  all features and `track` without default features. Build the mock-free release CLI.
- [x] Add an independent core build to CI. Update the README layout and
  architecture status. Verify the harness can evaluate existing fixtures and
  the previous public import paths compile.

## Milestone 3 — demonstrate the cost of a new backend

### N. Establish a reusable contract suite · test agent

**Own** shared test helpers and a new test target in `crates/track/tests/`.
Depends on M. Use a recording port for service contracts and `MockHttp` for
adapter-specific wire assertions. Reuse existing provider fixtures. Keep the
suite independent of credentials, network services and production data.

- [x] Define a common set of expectations per capability. Run the applicable
  cases against all five adapters. For absent capabilities, require a clear
  unsupported result and zero writes. Check opt-in flags against exposed ports.
- [x] Add a test-only way to inject a backend into the normal command dispatch
  path before assigning O. Include the direct command parser, plan parser,
  services and presenter. Avoid growing the production backend list.
- [x] Freeze the expectations before the fictional adapter is written. Record
  a clean starting revision so the reviewer can inspect the exact diff.

### O. Add a fictional tracker · extension agent

**Own** the fictional adapter, fixtures and test registration only. Depends on N.
Use an unfamiliar identifier, issues and comments, a graph with a subset of kinds,
a custom field and no wiki. Use native states `Building` and `Shipped`.

| Case | Required evidence |
| --- | --- |
| Get, search and inspect | Same key, title, stage and typed attributes for the same item |
| Start and complete | Native `Building` and `Shipped` round-trip as `in_progress` and `done` |
| Create, patch and comment | Equivalent direct and plan requests, field alias conflicts detected, clear distinct from omission |
| Link | Identical ordered endpoints and direction for both paths |
| Dry run and unsupported actions | No mutations for dry runs, unsupported wiki, filter or link requests |
| Error and recovery | Stable error category on conflict and no duplicate create after a checkpointed retry |

- [x] Run the shared suite unchanged. If a case needs an edit in production
  commands or services, report the missing general contract to the lead with
  the failing test. Do not insert a special case for the fixture.

### P. Review the extension · independent reviewer

- [x] Compare O against N's starting revision. Require **zero provider-specific
  edits to shared handlers, domain or application services**. Confirm the fake
  cannot be selected in a production build. Re-run the [offline checks](#offline-checks).
- [x] Record the integration files and any necessary shared contract changes
  separately. If a shared feature was missing, implement it generically and
  repeat the exercise. Update the backend checklist with the verified steps.

## Offline checks

Run from the workspace root. Use targeted tests during development and these
checks at integration. [CI](../../.github/workflows/ci.yml) also runs on macOS and
Windows. The no-default-features checks target `track` alone because the harness
enables the mock feature.

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo clippy -p track --lib --bins --no-default-features -- -D warnings
cargo test --locked --workspace --all-features
cargo check --locked -p track --bins --no-default-features
cargo test --locked -p track --lib --no-default-features
cargo build --locked --release -p track --no-default-features
```

Verify the isolated core, host targets and both contract suites.

```sh
cargo test --locked -p track-core
cargo tree --locked -p track-core --edges normal
cargo check --locked --workspace --all-targets --all-features
cargo test --locked -p track --lib entrypoint::contracts
cargo test --locked -p track --test backend_contracts
```

## Live validation

1. Confirm the revision, binary, authorized targets, available permissions and
   cleanup options. Review individual ignored tests before selecting them.
   Some tests assume a particular project or skip without configuration.
2. Compare equivalent v2 and v3 operations against the same scope. Start with
   reads and dry runs. For writes, use uniquely named disposable records and
   record their IDs as soon as they are created. Avoid persistent changes to
   existing work. Use a disposable environment if deletion is unavailable.
3. Check remote state independently after each mutation. Verify both ends of
   links, untouched fields after patch, and absence of changes after rejected
   requests. Exercise the release binary directly as well as selected tests.
4. Clean up in reverse dependency order even on failure. Verify removal and
   report any remaining records or unsupported cleanup separately. Publish only
   aggregate coverage, results and exceptions. Keep skipped tests distinct
   from executed cases.
