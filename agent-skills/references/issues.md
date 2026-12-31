# Issue commands in detail

Read for less common work item operations: structured search, multi-line text, `--append-body`, raw v3 JSON payloads, attachments, batches, pagination, validation and verification.

## Operations Matrix

| Operation | YouTrack | Jira | GitHub | GitLab | Linear |
|-----------|----------|------|--------|--------|--------|
| Get | `track PROJ-123` | `track -b j PROJ-123` | `track -b gh i g 42` | `track -b gl i g 42` | `track -b lin ORE-123` |
| Get (full) | `track PROJ-123 --full` | `track -b j PROJ-123 --full` | `track -b gh i g 42 --full` | `track -b gl i g 42 --full` | `track -b lin ORE-123 --full` |
| Create | `track i new -p PROJ --title "T"` | `track -b j i new -p PROJ --title "T"` | `track -b gh i new -p owner/repo --title "T"` | `track -b gl i new -p 12345 --title "T"` | `track -b lin i new -p ORE --title "T"` |
| Update | `track i u PROJ-123 --title "New"` | `track -b j i u PROJ-123 --title "New"` | `track -b gh i u 42 --title "New"` | `track -b gl i u 42 --title "New"` | `track -b lin i u ORE-123 --title "New"` |
| Delete | `track i del PROJ-123` | `track -b j i del PROJ-123` | Not supported | `track -b gl i del 42` | `track -b lin i del ORE-123` |
| Search (structured) | `track i s --stage todo` | `track -b j i s --stage todo` | `track -b gh i s --stage todo` | `track -b gl i s --stage todo` | `track -b lin i s --stage todo` |
| Search (native) | `track i s "project: PROJ #Unresolved"` | `track -b j i s "project = PROJ"` | `track -b gh i s "is:open"` | `track -b gl i s "state=opened"` | `track -b lin i s "project: ORE #Unresolved"` |
| Comment | `track i cmt PROJ-123 -m "Text"` | `track -b j i cmt PROJ-123 -m "Text"` | `track -b gh i cmt 42 -m "Text"` | `track -b gl i cmt 42 -m "Text"` | `track -b lin i cmt ORE-123 -m "Text"` |
| Link | `track i link PROJ-1 PROJ-2` | `track -b j i link PROJ-1 PROJ-2` | `parent_of` / `child_of` | `track -b gl i link 1 2` | `track -b lin i link ORE-1 ORE-2` |
| Unlink | `track i ul PROJ-1 <rel-id>` | `track -b j i ul PROJ-1 <rel-id>` | Not supported | `track -b gl i ul 42 <rel-id>` | `track -b lin i ul ORE-1 <rel-id>` |
| Start / Done | `track i start PROJ-123` / `done` | same | same (reopen/close) | same (reopen/close) | same |
| History | `track i history PROJ-123` | `track -b j i history PROJ-123 --field status --since 7d` | `track -b gh i history 42` | `track -b gl i history 42` | `track -b lin i history ORE-123` |
| Inspect | `track i ix PROJ-1,PROJ-2 -I comments,links` | `track -b j i ix -q "project = PROJ" -I all` | `track -b gh i ix 42,43 -I comments` | `track -b gl i ix 42,43 -I links` | `track -b lin i ix ORE-1,ORE-2 -I all` |

## Canonical Flags & Legacy Aliases

- `--title` (aliases: `--summary`, `-s`)
- `--body` (aliases: `--description`, `-d`)
- `--append-body` (update only: appends Markdown losslessly; conflicts with `--body`/`--body-file`/`--json`)
- `--status` (alias: `--state`) and `--stage` (`triage|todo|in_progress|blocked|review|done|canceled`)
- `--kind` (alias: `--type`), `--milestone`, `--priority`, `--assignee` (repeatable), `--parent` (alias: `--parent-key`)
- `--label` (aliases: `--tag`, `-t`; replaces labels on update), `--add-label` (alias: `--add-tag`), `--remove-label` (alias: `--remove-tag`)
- `--field K=V` (alias: `-f`; pass `K=` on update to clear; comma-separated values parse as multi-value lists)
- `--expected-version <TOKEN>` (optimistic concurrency check on update where supported)

Passing `""` clears `--kind`, `--milestone`, `--priority`, `--parent`, or `--assignee` (also `"0"` for assignee).

## Link direction

Read `track issue link SOURCE TARGET -t KIND` as “SOURCE KIND TARGET”. The
same order applies to `from`, `kind`, `to` in a version 3 `link` operation.
Use canonical kinds for new scripts. Keep the same source and target when
converting an older link.

| Canonical kind | YouTrack and Linear aliases | Jira and GitLab aliases |
| --- | --- | --- |
| `blocks` | `required`, `required-for` | `depends`, `depend`, `dep` |
| `blocked_by` | `depends`, `depend`, `dep` | `required`, `required-for` |

Use `parent_of` (`parent`, `parent-of`) if the source is the parent or
`child_of` (`subtask`, `subtask-of`) if the target is the parent. GitHub
supports only these two kinds through sub-issues. See `track guide apply` for plan migration.

## Transition-Before-Patch Ordering

When `i u` specifies both field edits and a workflow move (`--status` or `--stage`), `track` validates both against the project schema and executes the **transition before the field patch**. If the transition is invalid, the command fails before mutating any field values.

`i start` and `i done` accept `--status <NAME>` (alias `--state`) and otherwise resolve the project schema's default status for `in_progress` or `done` (`is_default_for_stage`). If multiple statuses share that stage with no default, pass `--status "<name>"`.

## Bare-ID Shortcut & `inspect`

- **Bare-ID shortcut**: `track PROJ-123` = `track issue get PROJ-123` for keys shaped `ALPHANUM-DIGITS` with one dash. Numeric IDs (GitHub/GitLab) must use `track i g 42`. Global flags (`-b`, `-o`, `--select`) must precede the key; only `--full` may follow it.
- **`inspect` (alias `ix`)**: accepts comma-separated keys, `--ids <path>` (`-` = stdin), `--query` (`-q`), or `--template` (`-T`) with `--project` (`-p`). Opt-in context via `--include` (`-I`): `comments`, `links` (or `relations`), `subtasks`, `history`, `all`. Supports `--limit`, `--skip`, `--cursor`, `--all` in query mode, `-o jsonl` to stream 1 JSON object per item, and `--strict` to exit `6` (`partial_failure`) if any item fails.

## Multi-line Text Input (`--body-file`)

Use `--body-file <PATH>` (`-` = stdin) on `i new`, `i u`, `i cmt`, `a new`, `a u`, `a cmt`, `p new`, and `t create`/`update`:

```bash
track i new -p PROJ --title "Title" --body-file ./desc.md
track i cmt PROJ-1 --body-file - <<'EOF'
Multi-line comment
with **markdown**.
EOF
```

When an item has `body_lossy: true` (for example Jira ADF projected to Markdown), prefer `--append-body` on `track i u` so existing rich markup is preserved.

## Raw v3 JSON Payload Mode (`--json`)

`--json <JSON>` submits a raw `v3.0` `CreateWorkItem` (`i new`) or `WorkItemPatch` (`i u`) payload. It conflicts with all other field/validation/dry-run flags:

```bash
track i new --json '{
  "project_key": "PROJ",
  "kind": "Bug",
  "title": "Fix timeout",
  "body": "Reproduces behind proxy.",
  "initial_status": { "stage": "todo" },
  "priority": "High",
  "assignees": ["jdoe"],
  "labels": ["networking"],
  "parent_key": "PROJ-100",
  "attributes": {
    "Components": { "kind": "multi_enum", "value": ["TLS", "Auth"] },
    "Story Points": { "kind": "number", "value": 3 }
  }
}'

track i u PROJ-123 --json '{
  "body": { "append": "\nAdditional context." },
  "labels": { "add": ["triaged"], "remove": ["needs-info"] },
  "attributes": { "Components": null }
}'
```

Workflow transitions are separate from `WorkItemPatch`; use `track i start` / `done`, `--status` / `--stage`, or `transition_item` in `track apply`.

## Attachments

```bash
track i attachments PROJ-1
track i attach PROJ-1 a.log b.png [--comment "ctx"] [--silent]
track i cmt PROJ-1 -m "see log" --attach run.log
track a attachments <KEY> && track a attach <KEY> <PATHS>... [--minor-edit]
```

`--name` and `--mime-type` are only valid when uploading a single file. `--full` does not include attachments.

## Batch Operations

```bash
track i u PROJ-1,PROJ-2,PROJ-3 --priority High
track i start PROJ-1,PROJ-2
track i done PROJ-1,PROJ-2 --status Done
track i del PROJ-1,PROJ-2
```

Every item is reported; if any item fails, the command exits `6` (`partial_failure`).

## Pagination

| Flag | Behavior |
|------|----------|
| `--limit N` | Default **20** for `i s` / `a ls` / `a s`; default **10** for `i comments` / `a comments` |
| `--skip N` | Offset skip (emulated over cursor pages when needed; conflicts with `--cursor`/`--all`) |
| `--cursor TOKEN` | Native opaque cursor returned by the previous page (conflicts with `--skip`/`--all`) |
| `--all` | Auto-paginate up to `TRACK_MAX_RESULTS` (default **1000**) |

In `-o text` (default), a stdout `# ...` footer states completeness or the next `--cursor` / `--skip` hint. When `--all` hits `TRACK_MAX_RESULTS`, `-o text` names the cap in the stdout footer and `-o jsonl` writes a `warning:` line to stderr so stdout stays pure JSONL. Repeating cursor pages fail with `pagination_stalled` (exit `1`).

```bash
track i s --stage todo --limit 20
track i s --stage todo --limit 20 --cursor <TOKEN>
track i s --stage todo --all
TRACK_MAX_RESULTS=5000 track -o jsonl i s --stage todo --all
track -o jsonl i s --stage todo --select key,title,status.stage
```

## Field Validation & Verification

| Mode | Flag | Behavior |
|------|------|----------|
| Default | (none) | Rejects what the backend would reject or drop (uses schema in cache or already fetched) |
| Strict | `--validate` | Requires schema fetch; rejects unknown fields and out-of-set values |
| Off | `--no-validate` | Sends fields verbatim |

- **YouTrack, GitHub, GitLab, Linear**: `exhaustive_fields` is strict (unknown attributes error; on GitHub/GitLab use `--status`/`--stage`, `--assignee`, `--label`, and `--milestone` rather than `--field`, and note `canceled` maps to `closed` / `not_planned` on GitHub and `closed` on GitLab).
- **Jira**: Unknown attributes warn rather than hard-error; known `Priority`, `Type`, and `Components` values are checked before write.
- **`--dry-run`**: Validates against live/cached schema without writing.
- **Post-action verification**: Ignored fields trigger `warning:` on stderr (exit `0`). `--verbose` (`-v`) prints field diffs in text mode.
