# Output formats, streams and errors

Read for the exact 2-format output contract (`-o text` and `-o jsonl`), stdout/stderr stream rules, and every error code.

## Exit Codes & Output Streams

- **Exit code**: `0` = success; failures exit `1`–`7` by kind (see Errors). A partially applied write (some fields ignored by the backend) still exits `0` with `warning: ...` on stderr.
- **Two output formats** (`-o, --format <text|jsonl>`, or `TRACK_OUTPUT=text|jsonl`; explicit `-o` always wins):
  1. **`text`** (default): Compact plain text with zero ANSI colors, TSV tables (`# key\t...`) + `# N shown, ...` completeness footers on stdout, 2-space indented `body:` / `comments:` blocks, and 1-line `<verb> <key> ...` write receipts.
  2. **`jsonl`**: Compact JSON Lines — 1 JSON object per line. Top-level arrays (`i s`, `p ls`, `t ls`, `i comments`, `i history`, `a ls`, `a s`) and `issue inspect` stream one compact JSON object per line (empty lists emit 0 lines); single-object commands (`i g`, `p f`, `context`, `prime`, `doctor`, `apply`, single writes, batch mutation summaries) emit 1 compact JSON line. Nested arrays stay inside their line. `completions` rejects `-o jsonl`.
- **stderr** carries diagnostics — warnings (`warning: ...`), `TRACK_MAX_RESULTS` cap warnings in `-o jsonl`, and errors (3-line plain text in `-o text`, or 1-line `{"error": ...}` JSON when `-o jsonl` is active). Never parse stdout for error objects; check the exit code and read stderr.

## Compact text output (default, `-o text`)

`text` is the default output format in `track` v3.0: uncolored compact plain text designed for both humans and AI agents, with explicit completeness footers and zero decoration.

```text
$ track i s --stage todo,in_progress --limit 2
# key	stage	status	priority	assignee	title
PROJ-123	in_progress	In Development	Major	jdoe	Fix login timeout under proxy
PROJ-124	todo	Open	-	-	Add CLI --cursor flag
# 2 shown of 42; more may exist: --skip 2, or --all for everything
```

Both canonical `stage` and backend-exact `status` appear on every row. Multiple assignees are comma-joined (`jdoe,bob`).

Single-item detail (`track PROJ-123`):
```text
PROJ-123  Fix login timeout under proxy
status: In Progress [in_progress] | priority: Major [high] | kind: Bug | assignees: jdoe | milestone: v3.0 | parent: PROJ-100
fields: Components=TLS, Auth | Story Points=3
meta: project: PROJ | labels: networking | created: 2026-05-01 | updated: 2026-05-01
body:
  Reproduces when `SSL_CERT_FILE` is set.
```
`fields:` is omitted when `attributes` has no displayable values. When `body_lossy` is `true`, the body heading reads: `body (lossy markdown projection; prefer --append-body on update):`.

Write receipts (`track i u ...`, `i start`, `i done`, `i new`):
```text
updated PROJ-123  Fix login timeout under proxy | status: Done [done] | priority: Major | assignees: jdoe | Components: TLS, Auth
```

| Command | Compact text output (`-o text`) |
|---------|---------------------------------|
| `issue search` | TSV rows with header `# key\tstage\tstatus\tpriority\tassignee\ttitle`, then `# N shown, ...` footer |
| `issue get` | Key + title, `status:` line, optional `fields:` line, `meta:` line, then 2-space indented `body:` |
| `issue get --full` | Same, plus `relations (N):` (`[kind] id -> target_key`), `subtasks (N):`, and `comments (N):` (indented) |
| `issue inspect` | `---`-separated item detail blocks (with requested includes), ending with `# inspected N (S ok, F failed)` |
| `issue create` / `update` / `start` / `done` | 1-line `<verb> <key> ...` receipt showing final status, stage, and set fields |
| `issue link` / `unlink` / `delete` / `comment` | 1-line lowercase receipt (`linked ...`, `unlinked ...`, `deleted ...`, `commented ...`) |
| `project list` / `tags list` / `project fields` | TSV rows (`# key\t...`, `# name\t...`, `# field\t...`) + `# N shown, complete` footer |
| `article list` / `search` | TSV rows (`# key\tproject\tupdated\ttitle`) without body (`article get` prints full 2-space indented `body:`), plus completeness footer |
| `context` | `track prime` briefing (plus unresolved items TSV when `--include-issues`) |

## Errors

Failures print up to three lines on stderr and exit with a code that names the kind:

```text
Error: Unknown field 'Prio'. Did you mean 'Priority'? Available fields: Status, Priority, Type
Code: unknown_field
Hint: `track prime` lists this project's fields and their values; --no-validate sends the fields as given.
```

With `-o jsonl`, stderr defaults to one single-line JSON object:
`{"error": {"code": "...", "message": "...", "hint": "...", "retryable": false}}`.
`--error-format text|json` (alias `jsonl`, or `TRACK_ERROR_FORMAT`) overrides explicitly.

| Exit | Meaning | Codes |
|------|---------|-------|
| 0 | Success (partially applied writes emit `warning:` on stderr) | |
| 1 | Any other failure | `api`, `parse`, `io`, `pagination_stalled`, `error` |
| 2 | Usage: command line did not parse | (clap's own message) |
| 3 | Not found | `item_not_found`, `project_not_found`, `not_found`, `template_not_found`, `unknown_topic` |
| 4 | Not allowed or not configured | `auth`, `permission`, `not_configured`, `token_refused` |
| 5 | Refused as given: fix the command | `unknown_field`, `invalid_value`, `read_only_field`, `invalid_state`, `invalid_input`, `select_no_match`, `unsupported`, `unsupported_filter`, `conflict` |
| 6 | Some items of a batch failed | `partial_failure` |
| 7 | Retryable: run again later | `network`, `rate_limited`, `server` |

| Code | Meaning |
|------|---------|
| `auth` | Token was rejected |
| `permission` | Token is valid but lacks permission |
| `item_not_found`, `project_not_found`, `not_found` | Resource missing or invisible; `project_not_found` suggests the nearest cached project key |
| `unknown_field`, `invalid_value`, `read_only_field` | Pre-write schema validation failed; message lists valid names/values |
| `invalid_state` | Transition requested a status/stage invalid for this project/kind |
| `template_not_found` | Unknown `-T` template |
| `unknown_topic` | Unknown `track guide` topic; message lists valid topics |
| `select_no_match` | `--select` matched nothing on a read (warning on writes) |
| `not_configured`, `token_refused` | Missing config, or repo `.track.toml` tried to redirect token |
| `invalid_input`, `unsupported` | Bad flags/JSON or capability port not implemented by this backend |
| `unsupported_filter` | Structured `FilterSpec` predicate unsupported by this backend (e.g. `is_ready`) |
| `conflict` | Optimistic concurrency / `expected_version` mismatch |
| `partial_failure` | Some items in a batch or `--strict` inspect failed |
| `rate_limited`, `server`, `network` | Retryable backend or connectivity failure |
| `parse`, `pagination_stalled`, `io` | Unexpected response or local I/O error |
| `error` | Anything else |

Per-item failures in batch results (`issue update A,B`, `issue inspect`) include `code` beside `error`.
