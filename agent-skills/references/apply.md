# Declarative apply plans (`version: 3`)

Read when a task needs several ordered, dependent writes: `track apply plan.json`.

## Overview

`track apply <plan.json>` executes a `version: 3` JSON declarative plan against the selected backend (use `-` to read from stdin). Unknown JSON fields are rejected (`deny_unknown_fields`).

```bash
track apply plan.json --dry-run
track -o jsonl apply plan.json --validate --resume plan.journal.json
```

## Key Rules

- **Version**: Must be `"version": 3`. Legacy `version: 1` plans, `customFields`, and `$type` wrappers are rejected.
- **`defaults`**: Optional `{ "project": "PROJ", "validate": true }`. CLI flags (`--validate` / `--no-validate`) override `defaults.validate`.
- **`--dry-run`**: Validates plan schema, `$ref` DAG order, capabilities (`deletable_items`, `relation_kinds`, `unlink`, `FilterCaps`), and pre-checks writes against the project schema without mutating remote state.
- **`--resume <path>`** stores a private JSON journal (`0600` on Unix) with `version`, `plan_checksum`, `completed`, `refs`, and `results`. A multi-step create can also save `pending_create` with the operation index and new key. Omitting `--resume` or using `--dry-run` writes no journal.
- **Local refs**: `create_item` may declare `"ref": "epic"`. Later operations reference it as `"$epic"` (in `parent_key`, `item`, `from`, `to`). Refs must be defined before use.
- **Deletes**: Real `delete_item` operations require `--allow-delete` and backend `deletable_items` capability (`false` on GitHub). `--dry-run` may inspect delete plans without `--allow-delete`.

## Operations (`op`)

| `op` | Key Fields |
|------|------------|
| `create_item` | `title` (required), `ref?`, `project?`, `kind?`, `milestone?`, `body?`, `status?`, `priority?`, `assignees?`, `labels?`, `parent_key?`, `attributes?`, `dedupe?` |
| `patch_item` | `item` (required), `title?`, `body?`, `kind?`, `milestone?`, `priority?`, `assignees?`, `labels?`, `parent_key?`, `attributes?`, `expected_version?` |
| `transition_item` | `item` (required), `target` (required), `transition_attributes?`, `comment?`, `expected_version?` |
| `comment` | `item` (required), `body` (required) |
| `link` | `from` (required), `kind?` (defaults to `"relates_to"`), `to` (required) |
| `unlink` | `from` (required), `relation_id` (required) |
| `delete_item` | `item` (required) |

### Field Semantics

- **`body` in `patch_item`**: Plain string (`"new text"`) replaces; `{"replace": "..."}` replaces explicitly; `{"append": "..."}` appends losslessly (preferred when `body_lossy` is `true`).
- **`labels` in `patch_item`**: Array (`["bug"]`) replaces all labels (`[]` clears all); `{"add": ["v3"], "remove": ["triage"]}` applies an incremental delta.
- **`attributes`**: Plain values (`"TLS"`, `3`, `true`, `["Core", "CLI"]`) coerced via the project schema. In `patch_item`, set an attribute to `null` to clear it (`"Components": null`); omit the key to leave it unchanged.
- **`status` / `target`**: Either an exact status name string (`"Done"`) or a canonical stage object (`{"stage": "in_progress"}`).
- **`dedupe`**: `{ "query": ..., "on_match": "reuse" }`. `query` accepts either a **structured `FilterSpec` object** (must be non-empty; unknown keys rejected) or a **native query string**.
- **`link.kind`**: Canonical values `relates_to` (default), `blocks`, `blocked_by`, `parent_of`, `child_of`, `duplicates`, `duplicated_by`, or custom backend link type.

## Example Plan (`version: 3`)

```json
{
  "version": 3,
  "defaults": { "project": "PROJ", "validate": true },
  "operations": [
    {
      "ref": "epic",
      "op": "create_item",
      "kind": "Epic",
      "title": "Hexagonal v3 Refactor",
      "priority": "High",
      "labels": ["architecture"],
      "attributes": { "Components": ["Core", "CLI"], "Points": 5 },
      "dedupe": {
        "query": {
          "project": "PROJ",
          "stages_not_in": ["done", "canceled"],
          "text": "Hexagonal v3 Refactor"
        },
        "on_match": "reuse"
      }
    },
    {
      "ref": "task1",
      "op": "create_item",
      "title": "Define canonical WorkItem",
      "parent_key": "$epic",
      "status": { "stage": "in_progress" }
    },
    {
      "op": "patch_item",
      "item": "$epic",
      "body": { "append": "\nTracked by $task1." },
      "labels": { "add": ["v3"] },
      "attributes": { "Components": null }
    },
    {
      "op": "transition_item",
      "item": "$task1",
      "target": { "stage": "done" }
    },
    {
      "op": "link",
      "from": "$epic",
      "kind": "blocks",
      "to": "$task1"
    },
    {
      "op": "comment",
      "item": "$epic",
      "body": "Initialized by v3 apply plan."
    }
  ]
}
```

## Output Shape (`-o jsonl`, emitted on 1 compact line)

```json
{
  "success": true,
  "dry_run": false,
  "resumed": false,
  "summary": {
    "total": 6,
    "by_status": { "created": 2, "updated": 1, "transitioned": 1, "linked": 1, "commented": 1 },
    "by_op": { "create_item": 2, "patch_item": 1, "transition_item": 1, "link": 1, "comment": 1 }
  },
  "refs": { "epic": "PROJ-10", "task1": "PROJ-11" },
  "results": [
    { "index": 0, "op": "create_item", "status": "created", "key": "PROJ-10", "ref": "epic" },
    { "index": 1, "op": "create_item", "status": "created", "key": "PROJ-11", "ref": "task1" },
    { "index": 2, "op": "patch_item", "status": "updated", "key": "PROJ-10" },
    { "index": 3, "op": "transition_item", "status": "transitioned", "key": "PROJ-11" },
    { "index": 4, "op": "link", "status": "linked", "key": "PROJ-10" },
    { "index": 5, "op": "comment", "status": "commented", "key": "PROJ-10" }
  ]
}
```

Valid `status` values (`PlanOpStatus`): `created`, `reused`, `updated`, `transitioned`, `commented`, `linked`, `unlinked`, `deleted`, `planned`, `skipped`, `failed`.

Sequential execution stops on the first failure. In JSONL mode, read `success`
and the failed entry in `results` on stdout. Use `error_code` for decisions
and `error` for the human-readable message. A stale version reports
`"error_code":"conflict"`. If earlier writes succeeded, the command can exit
6 for a partial failure while the operation still reports `conflict`.

Retrying with the same `--resume <path>` and unchanged plan skips completed
operations and reuses a checkpointed create key. If saving a checkpoint failed,
verify the remote changes before retrying. The last write may have succeeded
without being recorded locally.

## Upgrading from Track 2

Track 2 reads version 1 plans. For example, this Linear plan makes `LAB-2` block `LAB-1`.

```json
{"version":1,"operations":[{"op":"link","source":"LAB-1","type":"depends","target":"LAB-2"}]}
```

The equivalent version 3 plan uses a canonical direction.

```json
{"version":3,"operations":[{"op":"link","from":"LAB-1","kind":"blocked_by","to":"LAB-2"}]}
```

On Linear and YouTrack, convert `depends` to `blocked_by` and `required`
or `required-for` to `blocks`. On Jira and GitLab, convert `depends` to
`blocks` and `required` or `required-for` to `blocked_by`. On all five
services, `subtask-of` means `child_of` and `parent-of` means `parent_of`.

Convert `create_issue` to `create_item` and `summary` to `title`. For `update_issue`,
use `patch_item` for field changes and `transition_item` for status changes.
Convert `issue` references to `item`. Result entries now identify items with
`key`, and dry-run operations report status `planned` instead of `dry_run`.

**Check partial writes first.** Compare Track 2's resume file and results with
the server, including the last attempted operation. Finish with Track 2, the
unchanged plan and original resume file if safe. Otherwise migrate only
outstanding work, substituting real keys for refs to finished creates.
Replaying completed creates can produce duplicates.

Track 3 rejects version 1 plans and journals. Changing the version field
alone cannot convert either file. Dry-run the converted plan and use a fresh
`--resume` path. Keep that file and the exact plan bytes for retries.
