---
title: Commands
description: Full command reference and aliases for the track CLI.
---

## Issue shortcuts

```bash
track PROJ-123              # Get issue (shortcut)
track PROJ-123 --full       # With comments, links, subtasks
track open PROJ-123         # Open in browser
```

## Issue commands

```bash
# Get
track issue get PROJ-123
track i g PROJ-123 --full

# Create (fields are validated by default)
track issue create -p PROJ -s "Summary" -d "Description"
track i new -s "Subtask" --parent PROJ-100 --priority "Major"
track i new -p PROJ -s "Title" --field "Priority=Major"
track i new -p PROJ -s "Title" --field "Priority=Major" --dry-run   # Check only
track i new -p PROJ -s "Title" --field "Custom=x" --no-validate     # Send as given

# Update (single or batch)
track issue update PROJ-123 --summary "New title"
track i u PROJ-123 --field "Priority=Critical"
track i u PROJ-1,PROJ-2,PROJ-3 --field "Priority=Major"  # Batch update

# State transitions (single or batch)
track issue start PROJ-123              # In progress
track issue complete PROJ-123           # Done
track i start PROJ-1,PROJ-2,PROJ-3      # Batch start
track i done PROJ-1,PROJ-2 --state Done # Batch complete

# Search (with query or template)
track issue search "project: PROJ #Unresolved" --limit 20
track i s "project: PROJ State: Open"
track i s --template unresolved --project PROJ  # Use query template
track i s "project: PROJ #Unresolved" --all     # Fetch all pages
track i s "project: PROJ #Unresolved" -o json --select id_readable,summary  # Projected JSON
track i s "project: PROJ #Unresolved" -o jsonl                               # JSON Lines

`--select` (JSON/JSONL only) works with every command that prints JSON. It
takes comma-separated dotted paths and keeps only those fields;
`fields.<Name>` is a custom field by name. A field the issue has but with no
value gives `null`, and a path missing from one record is left out of that
record. A read that matches nothing at all exits 5 (`select_no_match`). After
a write the change is already made, so a miss is a warning on stderr and the
command prints its full JSON output and exits 0. Text output (including
`-o agent`) rejects the flag.

# Inspect many issues with opt-in context
track issue inspect PROJ-1,PROJ-2,PROJ-3 -o json
track i ix --ids ids.txt --include comments,links -o json
track i ix --query "project: PROJ #Unresolved" --all --include all -o json
track i ix --template unresolved --project PROJ --limit 50 --jsonl

# Delete (single or batch)
track issue delete PROJ-123
track i del PROJ-1,PROJ-2,PROJ-3        # Batch delete
```

## Batch inspect

Use `track issue inspect` when you need one structured context capture for a
set of issues before reviewing, summarizing, auditing, or bulk-editing them. It
fills the gap between `issue search` (many issues, base fields only) and
`issue get --full` (one issue with extra context).

```bash
# Comma-separated IDs; default is fast issue fields only
track i ix PROJ-1,PROJ-2,PROJ-3 -o json

# IDs from a file, with selected context
track i ix --ids ids.txt --include comments,links -o json
track i ix --ids - --include all --jsonl < ids.txt

# Query/template-selected issue sets
track i ix --query "project: PROJ #Unresolved" --all --include comments,links -o json
track i ix --template unresolved --project PROJ --limit 50 --include history -o json
```

Supported issue-set modes:

- Positional comma-separated IDs.
- `--ids <path>` with one issue ID per line, or `--ids -` for stdin.
- `--query <query>` with `--limit`, `--skip`, or `--all`.
- `--template <name> --project <project>` using a `[workflow_pack]` query first,
  then cached built-in templates.

Context is opt-in with `--include comments,links,subtasks,history,all`. The
JSON report is shaped for automation:

```json
{
  "total": 3,
  "succeeded": 2,
  "failed": 1,
  "issues": [{ "id_readable": "PROJ-1", "comments": [], "links": [] }],
  "errors": [{ "id": "PROJ-404", "error": "Issue not found: PROJ-404" }]
}
```

`total` counts results in this report. Query mode may also include
`query_total`, the backend-reported number of matches, so limited pages are not
mistaken for the full result set. Unsupported include capabilities appear as
per-issue `warnings`; other include fetch failures become per-issue errors.
`--all` and comments stop at the `TRACK_MAX_RESULTS` cap (1000 by default) and
say so: a capped issue set adds `capped_at` to the report (with a stderr hint,
and a note in text mode), and an issue whose comments were cut gets a
`comments` warning.
Pass `--strict` when a script should exit non-zero if any issue failed after
the full report is emitted. Use `--jsonl` for streaming one compact JSON object
per issue result.

## Comments

```bash
track issue comment PROJ-123 -m "Comment text"
track issue comments PROJ-123 --limit 10
```

## History

Show an issue's change history — the time-ordered timeline of field
transitions (status changes, assignee changes, etc.) with timestamps and
authors. Supported on all backends.

```bash
track issue history PROJ-123             # Full timeline, newest first
track i hist PROJ-123 --field status     # Only status transitions
track i history PROJ-123 --since 7d      # Last 7 days (s/m/h/d/w)
track -o json i history PROJ-123         # {"issue": id, "changes": [...]}
track -b gh i history 42                 # GitHub (numeric id)
```

`from`/`to` coverage varies by backend: Jira, YouTrack, and Linear carry the
prior value for every field; the event-based backends (GitHub, GitLab) populate
`from` only for `status`.

## Links

```bash
track issue link PROJ-1 PROJ-2              # Relates (default)
track issue link PROJ-1 PROJ-2 -t depends   # Depends on
track issue link PROJ-1 PROJ-2 -t subtask   # Subtask
track issue link PROJ-1 PROJ-2 -t clones    # Custom/admin-defined type

# Unlink (remove a link by its ID — get link IDs from `track i g PROJ-1 --full`)
track issue unlink PROJ-1 "142-3t/PROJ-2"   # YouTrack (composite ID)
track -b j  issue unlink PROJ-1 12345        # Jira (numeric link ID)
track -b gl issue unlink 42 789              # GitLab (numeric link ID)
```

**Built-in link types:** `relates`, `depends`, `required`, `duplicates`,
`duplicated-by`, `subtask`, `parent`. Unrecognized type names are passed
through to the backend as-is, so admin-defined types work without CLI changes.

### Custom link type mappings

Each backend maps canonical link type names to its native name (e.g. `"Blocks"`
on Jira). Override these in your config:

```toml
[jira.link_mappings]
depends = "Requires"
duplicates = "Cloners"

[youtrack.link_mappings]
depends = "Is required for"

[gitlab.link_mappings]
depends = "is_blocked_by"

[linear.link_mappings]
relates = "similar"
```

## Projects

```bash
track project list
track project get PROJ
track project fields PROJ               # Custom fields
track project create -n "Name" -s "KEY" # YouTrack only
```

## Tags

```bash
track tags list   # Lists tags/labels for the configured backend
```

GitHub and GitLab use labels instead of tags; the CLI maps labels to the common
`IssueTag` model.

## Custom fields admin (YouTrack only)

```bash
track field list            # List custom field definitions
track field create ...      # Create a custom field
track bundle list           # List bundles
track bundle create ...     # Create a bundle
```

## Articles (Knowledge Base)

YouTrack uses its built-in Knowledge Base; Jira uses Confluence (at the same
domain with a `/wiki` path).

```bash
# YouTrack
track article list --project PROJ
track article create --project PROJ --summary "Title" --content "Body"
track article update KB-A-1 --content-file ./doc.md

# Jira/Confluence (numeric space ID for --project)
track -b j article list --project 65957 --limit 20
track -b j article create --project 65957 --summary "Title" --content "Body"
```

## Config

```bash
track config test            # Test connection
track config show            # Show current config
track config backend jira    # Set default backend
track config project PROJ    # Set default project
track config set <key> <value>
track config get <key>
track config keys            # List available config keys
track config path            # Show config file path
track config trust           # Allow this directory's .track.toml to receive your own token
track config untrust         # Revoke config trust for this directory
track config set system_certs true  # Also trust the OS certificate store (HTTPS proxies)
```

## Doctor (Backend Capability Audit)

`track doctor` goes beyond `config test`. It runs non-mutating checks for
configuration validity, auth/connectivity, project resolution, issue search and
read, comments, links, field schema, field admin, articles, and optional local
write validation.

```bash
track doctor                              # Audit the configured backend
track doctor --all-backends               # Audit every configured backend
track -b gitlab doctor                    # Audit a specific backend
track doctor --project PROJ               # Use a project for scoped checks
track doctor --write-check                # Validate write payloads locally only
track doctor --all-backends --strict -o json  # CI-friendly failure on failed checks
```

Each check reports `ok`, `degraded`, `failed`, or `skipped`. `degraded` usually
means the backend is reachable but a token scope or optional capability is
limited; `skipped` means the backend does not support that capability. `doctor`
never mutates remote backends, and `--write-check` only validates against the
fetched project schema.

## Cache

```bash
track cache refresh                 # Refresh local cache
track cache refresh --if-stale 1h   # Only refresh if older than 1 hour
track cache status                  # Check cache age and freshness
track cache show                    # Show cached data
track cache path                    # Show cache location
```

## Workflow packs

Offline commands. No tracker credentials required.

```bash
track workflow list                 # Pack queries, then unshadowed built-ins
track -o json workflow list
track workflow show                 # Selected pack + source; JSON null if none
track workflow validate             # Collision is a warning; semantic errors exit 1
```

`list` JSON items include `name`, `description`, `query`, `source`, and
`shadows_builtin`. `validate` JSON is
`{valid, source, errors, warnings:[{code, query, message}]}`. See
[configuration](/configuration/#workflow-packs) for the `[workflow_pack]`
schema.

Cached built-in templates are backend-scoped: `workflow list` only shows cache
templates whose backend matches the selected one, and a cache written by
another backend is ignored rather than leaked. Pack queries always list and
keep winning on name collisions (shadowing).

### GitLab assignees

GitLab `issue create`/`update` `--assignee` (and the same field in `apply`
plans) accepts `@username`/`username` (resolved case-insensitively), a numeric
user id (verified server-side; unknown ids fail the operation instead of being
silently dropped), and `""`/`"0"`/`"@0"` to clear assignees:

```bash
track -b gl i u 42 --assignee @username
track -b gl i u 42 --assignee 7
track -b gl i u 42 --assignee ""            # clear
```

## Field validation

Field updates are checked before they are sent, on every `issue create`, `issue update` and
`apply` operation:

| Mode | Flag | What is rejected |
|------|------|------------------|
| Default | (none) | Only what the backend would reject or silently drop (see below) |
| Strict | `--validate` | What the default rejects, plus any field name not in the project schema and any value outside a listed value set. Names and values the backend itself takes (`State` for `Status`, `done` on GitHub) still pass. Failing to fetch the schema is an error |
| Off | `--no-validate` | Nothing; fields are sent as given |

What the default mode can reject depends on how much a backend's schema says:

| Backend | Unknown field name | Invalid value |
|---------|--------------------|---------------|
| YouTrack | Error | Error, for every field with a value list |
| GitHub, GitLab | Error. Only the state and `Assignee` are settable with field flags; use `--tag` for labels | Error for the state (anything that is not open/closed or an alias of them) |
| Jira | Warning | Error for `Priority`, `Type` and `Components` when their lists were read from the instance; the status is left to the API |
| Linear | Error. The state, `Priority`, `Assignee`, `Labels` (or `Tags`) and `Project` are settable | Error for the state and `Priority`; assignee, labels and project are left to the API |

An error names the fix: `Unknown field 'Prio'. Did you mean 'Priority'? Available fields: State,
Priority, Type`, or the list of valid values with the nearest one.

The default check never costs an extra request. It uses the schema the command already needs
(any `--field` needs it for typing) or a cached one. With only `--state`, `--priority` or
`--assignee` and no cache, nothing is checked. `--dry-run` no longer needs `--validate`: it
checks, reports, and writes nothing. A dry run always reads the schema, and asks the tracker for
the issue it would update, so when either cannot be had it fails instead of reporting fields it
did not check.

`issue start` and `issue complete` check the state before they write. When the project's state
field has no state with the backend's default name, the command fails without touching the
issue and lists the states the project does have (`Invalid value 'Develop' for field 'State'.
Valid values: Open, In Progress, Done. Pass --state <NAME> to choose one.`). `issue complete`
without `--state` uses the project's only resolved state when there is exactly one. An explicit
`--field` skips the check and every lookup.

## Prime (agent briefing)

```bash
track prime                # Compact briefing: states, required fields, values, users, templates
track prime -p PROJ        # Brief on another cached project
track prime --max-values 5 # Tighter cap per field (default 12)
track -o json prime        # The same facts as JSON
track prime --hook=claude  # For session hooks (claude, codex, cursor, antigravity, gemini, orek)
```

Offline: reads the local cache and config only. See [AI agents](../ai-agents/).

## Context (aggregated project context)

```bash
track context                  # Aggregated context for a project or backend
track context --project PROJ   # Filter to a specific project
track context --refresh        # Force refresh from API
track context --include-issues # Include unresolved issues
track -o json context          # JSON for parsing
```

## Command aliases

| Full Command          | Aliases                          |
| --------------------- | -------------------------------- |
| `track issue`         | `track i`                        |
| `track issue get`     | `track i g`                      |
| `track issue create`  | `track i new`, `track i c`       |
| `track issue update`  | `track i u`                      |
| `track issue search`  | `track i s`, `track i find`      |
| `track issue inspect` | `track i ix`                     |
| `track issue delete`  | `track i rm`, `track i del`      |
| `track issue comment` | `track i cmt`                    |
| `track issue history` | `track i history`, `track i hist`|
| `track issue complete`| `track i done`, `track i resolve`|
| `track issue start`   | `track i start`                  |
| `track issue link`    | `track i link`                   |
| `track issue unlink`  | `track i ul`                     |
| `track project`       | `track p`                        |
| `track project list`  | `track p ls`                     |
| `track project fields`| `track p f`                      |
| `track tags`          | `track t`                        |
| `track article`       | `track a`, `track wiki`          |
| `track config`        | `track cfg`                      |
| `track workflow`      |                                  |
| `track context`       | `track ctx`                      |
| `track field list`    | `track field ls`                 |
| `track field create`  | `track field c`                  |
| `track bundle list`   | `track bundle ls`                |
| `track bundle create` | `track bundle c`                 |

## Output formats

```bash
track PROJ-123              # Text (default)
track -o json PROJ-123      # JSON
track --format json p ls    # JSON
```
