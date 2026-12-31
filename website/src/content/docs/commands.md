---
title: Commands
description: Full command reference and aliases for track, one command line for your project management and issue tracking tools.
---

`track` wraps the APIs of the project management and issue tracking tools it
supports behind one set of commands. The command names are the same on every
supported service; where a service limits what a command can do, this page or
[Supported Services](/track-cli/backends/) says so. Commands use your default
service, set with `track config backend`. To use another, pass the global
`-b`/`--backend` flag to one command or set the `TRACKER_BACKEND` environment
variable. Both take `youtrack`, `jira`, `github`, `gitlab` or `linear`. The flag
also takes the short forms `yt`, `j`, `gh`, `gl` and `lin`, for example
`-b gh`; the environment variable and the config key do not.

## Upgrading scripts from Track 2

Track 3 offers compact `text` and `jsonl`. Remove `--color`, replace `agent`
with `text` and migrate `-o json` to `-o jsonl`. Update `--select` and the code
that reads stdout. The first command reads a Linear issue with Track 2 and
the second reads the same issue with Track 3.

```text
$ track -b lin -o jsonl issue get LAB-1 --select id_readable,summary,fields.Priority
{"fields":{"Priority":"High"},"id_readable":"LAB-1","summary":"QA"}
$ track -b lin -o jsonl issue get LAB-1 --select key,title,priority.name
{"key":"LAB-1","priority":{"name":"High"},"title":"QA"}
```

- Use `key` and `title` on get, search, single create and single update.
  For `get --full`, change `issue.id_readable` to `item.key`, `issue.summary`
  to `item.title`, `links` to `relations` and `comments` to `comments.items`.
- Read search results one object per line, with zero lines for an empty
  search. Drop the separate `inspect --jsonl` flag. In Track 3, `inspect -o jsonl`
  streams one result per item in place of Track 2's single summary.
- Batch updates still emit one line. Use `items` and `errors` in place of
  `results`. Link results now use `from`, `kind` and `to`.
- Keep stderr separate. A missing Linear issue exits 3 on get with
  `error.code` set to `item_not_found`, formerly `issue_not_found`.
  Inspect reports per-item errors on stdout. With `--strict`, a partial
  inspection exits 6 after the last result. Track 2 exited 1.

Before moving an unfinished `track apply` run, [check its resume file and
outstanding operations](/track-cli/commands/#migrating-apply-plans).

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

# Search (with query or template; queries below are YouTrack/Linear syntax)
track issue search "project: PROJ #Unresolved" --limit 20
track i s "project: PROJ State: Open"
track i s --template unresolved --project PROJ  # Use query template (any service)
track i s "project: PROJ #Unresolved" --all     # Fetch all pages (up to 1000 results)
track i s --stage in_progress -o jsonl                                                                  # JSON Lines (1 item per line)
track i s --stage in_progress -o jsonl --select key,title,status.stage,attributes.Components.value      # Projected JSONL
```

The query strings on this page use YouTrack syntax, which Linear also
accepts. Jira, GitHub and GitLab each take their own query language; see
[Query Syntax](/track-cli/query-syntax/). Structured flags (`--stage`,
`--status`, `--priority`, `--kind`, `--assignee`, `--label`, `--milestone`,
`--text`) and `--template unresolved` (short `-T unresolved`) work across
services. `--all` stops at 1000 results unless `TRACK_MAX_RESULTS` sets a
higher cap, and it says so when it stops there with more results left.

`--select` (`-o jsonl` only) works with every command that prints JSONL. It
takes comma-separated dotted paths and keeps only those fields;
`attributes.<Name>.value` reads a custom attribute by name (case-insensitive).
Core nullable properties serialize as `null`, and a path missing from one
record is left out of that record. A read that matches nothing at all exits 5
(`select_no_match`). After a write the change is already made, so a miss is a
warning on stderr and the command prints its full JSONL output and exits 0.
Text output (`-o text`) rejects the flag.

```bash
# Inspect many items with opt-in context (compact text or streaming JSONL)
track issue inspect PROJ-1,PROJ-2,PROJ-3
track i ix --ids ids.txt --include comments,links -o jsonl
track i ix --query "project: PROJ #Unresolved" --all --include all -o jsonl
track i ix --template unresolved --project PROJ --limit 50 -o jsonl

# Delete (single or batch; GitHub cannot delete issues, close them instead)
track issue delete PROJ-123
track i del PROJ-1,PROJ-2,PROJ-3        # Batch delete
```

## Batch inspect

Use `track issue inspect` when you need one structured context capture for a
set of items before reviewing, summarizing, auditing, or bulk-editing them. It
fills the gap between `issue search` (many items, base fields only) and
`issue get --full` (one item with extra context).

```bash
# Comma-separated keys; default is fast base fields only
track i ix PROJ-1,PROJ-2,PROJ-3
track i ix PROJ-1,PROJ-2,PROJ-3 -o jsonl

# Keys from a file or stdin, with selected context
track i ix --ids ids.txt --include comments,links -o jsonl
track i ix --ids - --include all -o jsonl < ids.txt

# Query/template-selected item sets
track i ix --query "project: PROJ #Unresolved" --all --include comments,links -o jsonl
track i ix --template unresolved --project PROJ --limit 50 --include history -o jsonl
```

Supported item-set modes:

- Positional comma-separated keys.
- `--ids <path>` with one key per line, or `--ids -` for stdin.
- `--query <query>` with `--limit`, `--skip`, `--cursor`, or `--all`.
- `--template <name> --project <project>` using a `[workflow_pack]` query first,
  then cached server templates, then universal built-ins.

Context is opt-in with `--include comments,links,subtasks,history,all`. In
`-o text`, `inspect` prints `---`-separated item detail blocks ending with
`# inspected N (S ok, F failed)`. With `-o jsonl`, it streams one compact JSON
object per item as results arrive:

```json
{"success":true,"id":"101","key":"PROJ-1","title":"Fix auth","comments":[],"relations":[]}
{"success":false,"key":"PROJ-404","error":"Not found: PROJ-404","code":"item_not_found"}
```

Context the service does not support appears as per-issue `warnings`; other
failures to fetch the requested context become per-issue errors. `--all` and
comments stop at the `TRACK_MAX_RESULTS` cap (1000 by default) and say so: a
capped issue set adds a `# cut at TRACK_MAX_RESULTS=...` footer in `-o text`
(or a `warning:` line on stderr in `-o jsonl`), and an issue whose comments
were cut gets a `comments` warning. Pass `--strict` when a script should exit
non-zero if any issue failed after all items are emitted.

## Comments

```bash
track issue comment PROJ-123 -m "Comment text"
track issue comments PROJ-123 --limit 10
```

## History

Show an issue's change history — the time-ordered timeline of field
transitions (status changes, assignee changes, etc.) with timestamps and
authors. Works with every supported service.

```bash
track issue history PROJ-123             # Full timeline, newest first
track i hist PROJ-123 --field status     # Only status transitions
track i history PROJ-123 --since 7d      # Last 7 days (s/m/h/d/w)
track -o jsonl i history PROJ-123        # 1 HistoryEvent JSON object per line
track -b gh i history 42                 # GitHub (numeric id)
```

`from`/`to` coverage varies by service: Jira, YouTrack, and Linear carry the
prior value for every field, while GitHub and GitLab, which record history as
events, populate `from` only for `status`.

## Links

```bash
track issue link PROJ-1 PROJ-2                # Relates (default)
track issue link PROJ-1 PROJ-2 -t blocked_by  # PROJ-2 blocks PROJ-1
track issue link PROJ-1 PROJ-2 -t child_of    # PROJ-2 is the parent
track issue link PROJ-1 PROJ-2 -t clones      # Custom/admin-defined type

# Unlink (remove a link by its ID — get link IDs from `track i g PROJ-1 --full`)
track issue unlink PROJ-1 "142-3t/PROJ-2"   # YouTrack (composite ID)
track -b j  issue unlink PROJ-1 12345        # Jira (numeric link ID)
track -b gl issue unlink 42 789              # GitLab (numeric link ID)
```

With `-t blocks`, the first item blocks the second. With `-t blocked_by`,
the second blocks the first. Other canonical kinds are `relates_to` (default),
`duplicates`, `duplicated_by`, `parent_of` and `child_of`. GitHub supports
only `parent_of` and `child_of` through sub-issues.

Use canonical kinds in scripts and `track apply` plans. To migrate legacy
links, keep the same source and target and choose the kind for your service.

| Track 2 input | YouTrack and Linear | Jira and GitLab |
| --- | --- | --- |
| `depends` | `blocked_by` | `blocks` |
| `required`, `required-for` | `blocks` | `blocked_by` |

On all five services, `subtask` and `subtask-of` mean `child_of`.
The aliases `parent` and `parent-of` mean `parent_of`.
See [link type mappings](/track-cli/configuration/#link-type-mappings)
to configure custom names.

## Migrating apply plans

Track 2 takes version 1 plans. For a partially completed run, compare the
resume file and results with the server, including the last attempted write.
Finish with Track 2, the original plan and its `--resume` file if safe.
Otherwise convert only unfinished operations and replace refs to completed
creates with the actual keys. Replaying a create can duplicate an item.

For a fresh Linear run, this version 1 plan makes `LAB-2` block `LAB-1`.

```json
{"version":1,"operations":[{"op":"link","source":"LAB-1","type":"depends","target":"LAB-2"}]}
```

The equivalent Track 3 plan uses the canonical `blocked_by` direction.
YouTrack uses the same conversion. For a Jira or GitLab plan with `depends`,
use `blocks` instead.

```json
{"version":3,"operations":[{"op":"link","from":"LAB-1","kind":"blocked_by","to":"LAB-2"}]}
```

Track 3 rejects version 1 plans and journals. Editing the version number
alone cannot convert either. Check the new plan with
`track -b lin apply plan.json --dry-run`. Start with a fresh `--resume` path
and keep the file and exact plan bytes for retries. Run `track guide apply`
for all operations and result fields.

When `apply` returns a plan result, check `success` and read the failed
operation’s `results[].error_code` and `results[].error` on stdout. A stale
version retains the `conflict` code even if earlier operations succeeded and the
command exits 6 for a partial failure. Errors before a plan result is available,
such as malformed JSON, go to stderr.

## Projects

```bash
track project list
track project get PROJ
track project fields PROJ               # Custom fields
track project create -n "Name" -s "KEY" # YouTrack only
```

## Tags and labels

```bash
track tags list   # Lists tags/labels for the selected service
```

Only YouTrack calls these tags. Jira, GitHub, GitLab and Linear call them
labels, and `track tags` lists them all the same way.

## Custom fields admin (YouTrack only)

```bash
track field list            # List custom field definitions
track field create ...      # Create a custom field
track bundle list           # List bundles
track bundle create ...     # Create a bundle
```

## Wiki and docs

`track wiki` (also `track article`) reads and writes wiki pages. Where they
live depends on the service: YouTrack uses its built-in Knowledge Base, Jira
uses Confluence (at the same domain with a `/wiki` path), GitHub uses the
repository wiki, and GitLab uses the project wiki. Confluence pages cannot be
moved, GitHub wiki pages have no comments, and GitLab wiki pages have neither
comments nor moves. Linear is not supported.

```bash
# YouTrack
track article list --project PROJ
track article create --project PROJ --summary "Title" --content "Body"
track article update KB-A-1 --body-file ./doc.md

# Confluence through your Jira connection (numeric space ID for --project)
track -b j article list --project 65957 --limit 20
track -b j article create --project 65957 --summary "Title" --content "Body"

# GitHub repository wiki (--project is the configured owner/repo; pages are
# identified by their slug)
track -b gh article list
track -b gh article create --project owner/repo --summary "Title" --body-file ./doc.md

# GitLab project wiki (--project is the configured GitLab project ID)
track -b gl article list
track -b gl article create --project 12345 --summary "Title" --body-file ./doc.md
```

## Config

```bash
track config test            # Test connection
track config show            # Show current config
track config backend jira    # Set the default service
track config project PROJ    # Set default project
track config set <key> <value>
track config get <key>
track config keys            # List available config keys
track config path            # Show config file path
track config trust           # Allow this directory's .track.toml to receive your own token
track config untrust         # Revoke config trust for this directory
track config set system_certs true  # Also trust the OS certificate store (HTTPS proxies)
```

## Doctor (connection and feature checks)

`track doctor` goes beyond `config test`. It runs read-only checks of your
configuration, authentication and connectivity, project lookup, issue search
and read, comments, links, field schema, field administration, and wiki pages
(the `articles` check), plus an optional local check of write requests.

```bash
track doctor                              # Check the selected service
track doctor --all-backends               # Check every configured service
track -b gitlab doctor                    # Check one specific service
track doctor --project PROJ               # Use a project for scoped checks
track doctor --write-check                # Validate write payloads locally only
track doctor --all-backends --strict -o jsonl # CI-friendly failure on failed checks
```

Each check reports `ok`, `degraded`, `failed`, or `skipped`. `degraded` usually
means the service is reachable but a token scope or optional feature is
limited; `skipped` means the service does not support that feature. `doctor`
never changes anything on the service, and `--write-check` only validates
against the fetched project schema.

## Cache

```bash
track cache refresh                 # Refresh local cache
track cache refresh --if-stale 1h   # Only refresh if older than 1 hour
track cache status                  # Check cache age and freshness
track cache show                    # Show cached data
track cache path                    # Show cache location
```

## Workflow packs

These commands run offline. They read only your local config and cache, so
they need no credentials.

```bash
track workflow list                 # Pack queries, then unshadowed built-ins
track -o jsonl workflow list
track workflow show                 # Selected pack + source; JSONL null if none
track workflow validate             # Collision is a warning; semantic errors exit 1
```

`list` JSONL lines include `name`, `description`, `query`, `source`, and
`shadows_builtin`. `validate` JSONL is
`{valid, source, errors, warnings:[{code, query, message}]}`. See
[Configuration](/track-cli/configuration/#workflow-packs) for the `[workflow_pack]`
schema.

Cached built-in templates belong to one service: the cache records which
service it was written for, and `workflow list` only shows cached templates for
the selected service. A cache written for another service is ignored, not mixed
in. Pack queries always list and keep winning on name collisions (shadowing).

## GitLab assignees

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
| Default | (none) | Only what the service would reject or silently drop (see below) |
| Strict | `--validate` | What the default rejects, plus any field name not in the project schema and any value outside a listed value set. Names and values the service itself accepts (`State` for `Status`, `done` on GitHub) still pass. Failing to fetch the schema is an error |
| Off | `--no-validate` | Nothing; fields are sent as given |

What the default mode can reject depends on how much each service's schema reveals:

| Service | Unknown field name | Invalid value |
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
checks, reports, and writes nothing. A dry run always reads the schema and fetches the issue it
would update from the service, so if either is unavailable it fails instead of reporting fields
it did not check.

`issue start` and `issue complete` check the state before they write. When the project's state
field has no state with the name `track` uses by default on that service (for example `Develop`
for `issue start` on YouTrack), the command fails without touching the issue and lists the
states the project does have (`Invalid value 'Develop' for field 'State'.
Valid values: Open, In Progress, Done. Pass --state <NAME> to choose one.`). `issue complete`
without `--state` uses the project's only resolved state when there is exactly one. An explicit
`--field` skips the check and every lookup.

## Prime (agent briefing)

```bash
track prime                # Compact briefing: states, required fields, values, users, templates
track prime -p PROJ        # Brief on another cached project
track prime --max-values 5 # Tighter cap per field (default 12)
track -o jsonl prime       # The same facts as 1-line JSONL
track prime --hook=claude  # For session hooks (claude, codex, cursor, antigravity, gemini, orek)
```

Offline: reads the local cache and config only. See [For AI Agents](/track-cli/ai-agents/).

## Context (aggregated project context)

```bash
track context                  # Aggregated context for a project or service
track context --project PROJ   # Filter to a specific project
track context --refresh        # Force refresh from API
track context --include-issues # Include unresolved issues
track -o jsonl context         # 1-line JSONL for parsing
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
track PROJ-123              # Compact plain text (default, -o text)
track -o text PROJ-123      # Explicit compact plain text (or TRACK_OUTPUT=text)
track -o jsonl PROJ-123     # JSON Lines: 1 compact JSON object on 1 line
track --format jsonl p ls   # JSON Lines: 1 project JSON object per line
```
