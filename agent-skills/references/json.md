# JSONL output shapes and `--select`

Read before parsing `-o jsonl` output or narrowing it with `--select`.

## JSONL Output Shapes (`-o jsonl` / `TRACK_OUTPUT=jsonl`)

`-o jsonl` emits compact JSON Lines: **one compact JSON object per line** on stdout. Single-object commands emit 1 line; list commands (`i s`, `p ls`, `t ls`, `i comments`, `i history`, `a ls`, `a s`) and `issue inspect` stream 1 JSON object per line (0 lines when empty). Multi-line JSON examples below are formatted for readability; on the wire, each object is a single line.

**WorkItem** (`i g -o jsonl`, or each line of `i s -o jsonl`):
```json
{
  "id": "10234",
  "key": "PROJ-123",
  "project": { "id": "0-1", "key": "PROJ", "name": "Core Engine" },
  "kind": "Bug",
  "milestone": "v3.0",
  "title": "Fix login timeout under proxy",
  "body": "Reproduces when `SSL_CERT_FILE` is set.",
  "body_lossy": false,
  "status": { "name": "In Progress", "stage": "in_progress" },
  "priority": { "name": "Major", "level": "high" },
  "assignees": [{ "id": "u-7", "handle": "jdoe", "name": "Jane Doe" }],
  "labels": [{ "id": "l-1", "name": "networking", "color": "#d73a4a" }],
  "parent_key": "PROJ-100",
  "attributes": {
    "Components": { "kind": "multi_enum", "value": ["TLS", "Auth"] },
    "Story Points": { "kind": "number", "value": 3 }
  },
  "url": "https://tracker.example.com/issue/PROJ-123",
  "version": "W/\"1714565024\"",
  "created_at": "2026-05-01T10:00:00Z",
  "updated_at": "2026-05-01T12:03:44Z",
  "resolved_at": null
}
```

- `key` is the canonical human/CLI identifier (`PROJ-123`, `42` / `owner/repo#42`). Never pass opaque `id` to CLI commands.
- Core nullable properties (`kind`, `milestone`, `body`, `priority`, `parent_key`, `url`, `version`, `resolved_at`) always serialize as explicit `null` when unset, so `--select` never fails on items missing them.
- `status.stage` is normalized across all backends to one of: `triage`, `todo`, `in_progress`, `blocked`, `review`, `done`, `canceled`. `done` and `canceled` are terminal.
- `priority.level` is normalized to: `urgent`, `high`, `normal`, `low`, `none`.
- `attributes` is a sorted map of non-core custom/backend fields using adjacent `{ "kind": "...", "value": ... }` tagging. Valid `kind` values: `text`, `number`, `bool`, `date`, `period`, `enum`, `multi_enum`, `user`, `json`. `number` preserves exact integer vs float representation.
- `body_lossy` is `true` when `body` was projected lossily from rich markup (e.g. Jira ADF). Use `--append-body` or `{"append": "..."}` in `track apply` instead of replacing `body` verbatim.
- `resolved_at` is only a timestamp and can be `null` on finished items (e.g. Jira workflows that never set Resolution). Check `status.stage` (`done` or `canceled`) instead.
- **`--full`** wraps the item in a 1-line `WorkItemView` envelope:
  `{"item": {...}, "relations": [{"id", "kind", "direction?", "target_key", "target_id?", "target_title?", "native_type?"}], "comments": {"items": [{"id", "body", "author?", "created_at?"}], "capped": false}}`.
  When comments hit `TRACK_MAX_RESULTS`, `comments.capped` is `true` and a `warning:` line goes to stderr. Attachments are NOT included — use `track i attachments`.
- **`i s -o jsonl`** streams one `WorkItem` JSON object per line (0 lines when empty); when `--all` hits `TRACK_MAX_RESULTS`, a `warning:` line goes to stderr so stdout stays pure JSONL.
- **`i start` / `i done -o jsonl`** emits 1 line:
  `{"success": true, "id": "10234", "key": "PROJ-123", "action": "completed", "requested": {"stage": "done"}, "status": {"name": "Done", "stage": "done"}}`.
- **Batch mutations** (`i u A,B`, `i start A,B`, `i done A,B -o jsonl`) emit 1 summary line:
  `{"action": "updated", "succeeded": 1, "failed": 1, "items": [...], "errors": [{"key": "PROJ-404", "code": "not_found", "error": "..."}]}`.
- **`i del -o jsonl`** emits a 1-line success object with deleted key(s) or batch summary.
- **`i link -o jsonl`** emits `{"success": true, "from": "PROJ-1", "kind": "blocks", "to": "PROJ-2"}`.
- **`i unlink -o jsonl`** emits `{"success": true, "from": "PROJ-1", "relation_id": "..."}`.

**History** (`i history -o jsonl`, all backends):
Streams one `HistoryEvent` JSON object per line (ordered newest-first):
```json
{"at": "2026-05-01T12:03:44Z", "author": {"id": "u-7", "handle": "jdoe", "name": "Jane Doe"}, "field": "status", "from": "In Progress", "to": "Done"}
```

- Filter with `--field status` (canonical name; folds `status`/`state`) and `--since 7d` (`s`/`m`/`h`/`d`/`w`).
- Use `track i ix <keys> --include history` instead of looping `i history` per item.
- `from` coverage varies by backend: Jira/YouTrack/Linear carry prior values for every field; GitHub/GitLab are event-based and populate `from` mainly for `status`.

**Inspect** (`i ix -o jsonl`, streaming multi-item inspection):
Streams one compact JSON object per inspected item — either a success line or a per-item error line:
```json
{"success": true, "id": "10234", "key": "PROJ-123", "title": "...", "status": {"name": "In Progress", "stage": "in_progress"}, "comments": [...], "relations": [...], "subtasks": [...], "history": [...], "warnings": [{"include": "history", "message": "..."}]}
{"success": false, "key": "PROJ-404", "error": "Not found", "code": "not_found"}
```

- Each `"success": true` line flattens `WorkItem` fields with whichever `--include` sections were requested (`comments`, `links`/`relations`, `subtasks`, `history`, `all`).
- Unsupported include capabilities or capped comment fetches record entries in that item's `warnings`.
- If `--all` hits `TRACK_MAX_RESULTS`, a `warning:` line is emitted on stderr.
- Exit code is 0 even with per-item failures unless `--strict` (which exits 6 `partial_failure` after streaming all items).

## `--select` projection (`-o jsonl` only)

`--select` keeps only the listed comma-separated dotted paths in `-o jsonl` output. Paths walk through nested arrays automatically and work on `--full` and `inspect` lines.

```bash
track -o jsonl i s --stage in_progress --select key,title,status.stage,status.name,priority,assignees.handle,attributes.Components.value
track -o jsonl PROJ-1 --full --select item.key,item.status.stage,comments.items.body
track -o jsonl p ls --select key,name
track -o jsonl i g PROJ-1 --select 'key,attributes."Story Points".value'
```

- Every attribute has a `.value` child because `attributes` uses `{ "kind": "...", "value": ... }`.
- Attribute names match **case-insensitively** and emit the canonical stored key (e.g. `attributes.components.value` returns `{"attributes":{"Components":{"value":[...]}}}`).
- Quote segments containing `.` or `,` (e.g. `attributes."Est. time".value`).
- Selecting a child on a nullable object field (`priority.name`, `parent.key`, `author.handle`) when the parent is `null` projects `{"priority": null}` instead of failing.
- Array selections return `null` for non-matching elements, and fail with `select_no_match` if no element matches.
- A selection matching nothing on a read command exits 5 (`select_no_match`). After a write command it warns on stderr, prints the full JSONL result, and exits 0.
- Text output (`-o text`) rejects `--select`.

## Upgrading Track 2 scripts

Use `-o jsonl` for all projections. Update both `--select` and the consuming
code. Flag aliases such as `--summary` still work on writes, but JSON paths
use the new names.

| Output | Track 2 | Track 3 |
| --- | --- | --- |
| Get, search, single create or update | `id_readable,summary,description` | `key,title,body` |
| Project and priority | `project.short_name,fields.Priority` | `project.key,priority.name` |
| Full get | `issue.id_readable,issue.summary,links,comments` | `item.key,item.title,relations,comments.items` |
| Inspect summary | `issues.id_readable,errors.id` | Project each line with `success,key,title,code` |
| Batch update | `results.id_readable` | `items.key,errors.key` |
| Link | `source,linkType,target` | `from,kind,to` |

A Track 2 search with `-o json` returned an array. Read JSONL search results
one line at a time. Track 2's `inspect -o jsonl` emitted one summary unless
`--jsonl` was set. Drop that flag. Track 3 streams per-item results with
`-o jsonl`. With `--select success,key,title,code`, inspecting `LAB-1,LAB-404`
on Linear can yield these two lines.

```jsonl
{"key":"LAB-1","success":true,"title":"QA"}
{"code":"item_not_found","key":"LAB-404","success":false}
```

Check stdout for item failures even when exit status is 0. With `--strict`
this example exits 6 after both lines and reports `error.code` as
`partial_failure` on stderr. A direct get of the missing issue exits 3 with
`error.code` set to `item_not_found` (formerly `issue_not_found`). Keep text
warnings on stderr separate from JSONL results.

When `apply` returns a plan result, check `success` and read the failed
operation’s `results[].error_code` and `results[].error` on stdout. A stale
version retains the `conflict` code even if earlier operations succeeded and the
command exits 6 for a partial failure. Errors before a plan result is available,
such as malformed JSON, go to stderr.
