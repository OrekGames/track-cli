# JSON output shapes and `--select`

Read before parsing `-o json` output or narrowing it with `--select`.

## JSON Output Shapes

`-o json` is pretty-printed JSON for programmatic use; `-o jsonl` prints the same shapes compacted (one array element per line).

**WorkItem** (`i g`, each element of `i s`):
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
- **`--full`** wraps the item in a `WorkItemView` envelope:
  `{"item": {...}, "relations": [{"id", "kind", "direction?", "target_key", "target_id?", "target_title?", "native_type?"}], "comments": {"items": [{"id", "body", "author?", "created_at?"}], "capped": false}}`.
  When comments hit `TRACK_MAX_RESULTS`, `comments.capped` is `true` and a hint goes to stderr. Attachments are NOT included — use `track i attachments`.
- **`i s -o json`** returns a bare array of `WorkItem`; when more pages may exist, a hint with `--cursor` or `--skip` goes to stderr.
- **`i start` / `i done -o json`** returns:
  `{"success": true, "id": "10234", "key": "PROJ-123", "action": "completed", "requested": {"stage": "done"}, "status": {"name": "Done", "stage": "done"}}`.
- **Batch mutations** (`i u A,B`, `i start A,B`, `i done A,B -o json`) return:
  `{"action": "updated", "succeeded": 1, "failed": 1, "items": [...], "errors": [{"key": "PROJ-404", "code": "not_found", "error": "..."}]}`.
- **`i del -o json`** returns a success object with deleted key(s) or batch summary.
- **`i link -o json`** returns `{"success": true, "from": "PROJ-1", "kind": "blocks", "to": "PROJ-2"}`.
- **`i unlink -o json`** returns `{"success": true, "from": "PROJ-1", "relation_id": "..."}`.

**History** (`i history`, all backends):
Returns a bare JSON array of `HistoryEvent` objects (ordered newest-first):
```json
[
  {
    "at": "2026-05-01T12:03:44Z",
    "author": { "id": "u-7", "handle": "jdoe", "name": "Jane Doe" },
    "field": "status",
    "from": "In Progress",
    "to": "Done"
  }
]
```

- Filter with `--field status` (canonical name; folds `status`/`state`) and `--since 7d` (`s`/`m`/`h`/`d`/`w`).
- Use `track i ix <keys> --include history` instead of looping `i history` per item.
- `from` coverage varies by backend: Jira/YouTrack/Linear carry prior values for every field; GitHub/GitLab are event-based and populate `from` mainly for `status`.

**Inspect** (`i ix`, multi-item report):
```json
{
  "total": 3,
  "succeeded": 2,
  "failed": 1,
  "query_total": 12,
  "items": [
    {
      "id": "10234",
      "key": "PROJ-123",
      "title": "...",
      "status": { "name": "In Progress", "stage": "in_progress" },
      "comments": [...],
      "relations": [...],
      "subtasks": [...],
      "history": [...],
      "warnings": [{ "include": "history", "message": "..." }]
    }
  ],
  "errors": [{ "key": "PROJ-404", "error": "Not found", "code": "not_found" }]
}
```

- Each `items[]` entry flattens `WorkItem` fields with whichever `--include` sections were requested (`comments`, `links`/`relations`, `subtasks`, `history`, `all`).
- Unsupported include capabilities or capped comment fetches record entries in that item's `warnings`.
- `query_total` appears in query mode when known; `capped_at` appears when `--all` hits `TRACK_MAX_RESULTS`.
- Exit code is 0 even with per-item failures unless `--strict` (which exits 6 `partial_failure` after printing the full report).
- **`--jsonl`** (or `-o jsonl`): emits one compact object per line — `{"success": true, ...item}` or `{"success": false, "key", "error", "code?"}`.

## `--select` projection (JSON/JSONL only)

`--select` keeps only the listed comma-separated dotted paths in `-o json` or `-o jsonl` output. Paths walk through arrays automatically and work on `--full` and `inspect` envelopes.

```bash
track -o json i s --stage in_progress --select key,title,status.stage,status.name,priority,assignees.handle,attributes.Components.value
track -o json PROJ-1 --full --select item.key,item.status.stage,comments.items.body
track -o jsonl p ls --select key,name
track -o json i g PROJ-1 --select 'key,attributes."Story Points".value'
```

- Every attribute has a `.value` child because `attributes` uses `{ "kind": "...", "value": ... }`.
- Attribute names match **case-insensitively** and emit the canonical stored key (e.g. `attributes.components.value` returns `{"attributes":{"Components":{"value":[...]}}}`).
- Quote segments containing `.` or `,` (e.g. `attributes."Est. time".value`).
- Selecting a child on a nullable object field (`priority.name`, `parent.key`, `author.handle`) when the parent is `null` projects `{"priority": null}` instead of failing.
- Array selections return `null` for non-matching elements, and fail with `select_no_match` if no element matches.
- A selection matching nothing on a read command exits 5 (`select_no_match`). After a write command it warns on stderr, prints the full JSON result, and exits 0.
- Text output (including `-o agent`) rejects `--select`.
