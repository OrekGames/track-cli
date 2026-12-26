# Cache, context and mock mode

Read to understand the v4 2-file flat JSON cache, read-through lookups, `track prime`, `track context`, and `track-agent` evaluation.

## 2-File Flat JSON Cache (`version: 4`)

```bash
track cache refresh [--if-stale 24h]   # Fetch cacheable metadata
track cache status                     # Freshness, version, scope, counts
track cache show                       # Display cached snapshot & recent items
track -o jsonl cache show              # JSONL format (1 compact JSON line)
track cache path                       # Cache directory location
```

**Location**: `.tracker-cache/<backend>/` when `.track.toml` exists in the current directory, or `~/.tracker-cli/cache/<backend>/` globally. `TRACK_CACHE_DIR` overrides both.

Each backend directory contains **exactly two flat JSON files**:
- **`snapshot.json`** (`version: 4`): slowly changing metadata — `updated_at`, `backend`, `base_url`, `scope`, `default_project`, `current_user`, `projects`, `schemas` (`ProjectSchema` keyed by project key), `labels`, `link_types`, and optional `docs`.
- **`runtime.json`** (`version: 4`): small high-churn state — `scope`, `resolved_projects` (case-folded key/id resolutions), and `recent_items` (MRU list capped at 50 items).

Older v2/v3 shard directories (`index.json`, `projects/`, `backend/`, `kb/`, `runtime/`) are invalidated and best-effort cleaned up on refresh. A file with a mismatched `version != 4` or `scope` is ignored rather than leaking another instance's data.

## Read-Through Lookups

Commands that need a project key or schema for validation/coercion read from `snapshot.json` / `runtime.json` when fresh (default TTL `24h`), and write back what they fetch. A cached rejection is never final: before raising `unknown_field` or `invalid_value`, `track` re-fetches the schema live once. Read commands (`p ls`, `p f`, `t ls`, `i g`) always query the tracker; `p f` and `t ls` refresh the cache with their results.

| Control | Effect |
|---------|--------|
| `--no-cache` or `TRACK_NO_CACHE=1` | Bypass cache reads (`0`, `false`, `off`, or empty keep cache enabled). Mutations still update the cache |
| `TRACK_SCHEMA_TTL=7d` | Override cached schema/project resolution TTL (default `24h`) |
| `TRACK_CACHE_DIR=<path>` | Override base cache directory |

## Prime Command (`track prime`)

`track prime` runs **completely offline** from `snapshot.json` and `runtime.json` (zero network/TLS initialization). It prints:
- Backend status field name, states (`[stage]`, `*` / default marks), priorities, kinds, required fields, enum values, assignable users, labels, link types, `-T` templates, and recent items.
- Diagnostics for `usable`, `stale`, `scope_mismatch`, `incompatible_version`, and `missing` cache states.
- Use `track prime --hook=<agent>` (`orek|claude|codex|cursor|antigravity|gemini`) in session-start hooks; `-o jsonl` emits structured `PrimeContext` on a single JSON line.

## Context Command (`track context`)

```bash
track context [--project PROJ] [--refresh] [--include-issues] [--issue-limit 10]
track -o jsonl context
track context --include-issues
```

JSONL output (`-o jsonl`) emits a 1-line object with `generated_at`, `cache_updated_at`, `cache_age_seconds`, `stale`, `backend`, `base_url`, `default_project`, `current_user`, `projects`, `schemas`, `labels`, `link_types`, `query_templates`, `recent_items`, optional `docs`, and optional `items` (fetched via portable `FilterSpec { stages_not_in: [done, canceled] }` when `--include-issues` is set).

## Mock Mode & `track-agent` Evaluation

Setting `TRACK_MOCK_DIR=./fixtures/scenarios/<name>` routes commands to the offline `MockBackend` (compiled by default; stripped from `--no-default-features` release builds, which fail fast if `TRACK_MOCK_DIR` is set).

In v3.0, scenario evaluation and mock call-log management live on **`track-agent`** (`crates/agent-harness`) — `track eval` has been removed:

```bash
track-agent status                       # Show whether TRACK_MOCK_DIR is active
track-agent list                         # List scenarios under ./fixtures/scenarios
track-agent show <scenario-dir>          # Show scenario definition
track-agent evaluate <scenario-dir>      # Score existing call_log.jsonl (--min-score, --strict)
track-agent evaluate-all                 # Score all scenarios with non-empty call logs
track-agent clear <scenario-dir>         # Clear one scenario call log
track-agent clear-all                    # Clear all scenario call logs
track-agent run <scenario-dir>           # Run an LLM agent against a scenario
```

If live `track` output looks canned, check that `TRACK_MOCK_DIR` is unset.
