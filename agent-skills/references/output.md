# Output modes, streams and errors

Read for the exact output contract: what goes to stdout and stderr, `-o agent`, and every error code.

## Exit Codes & Output Streams

- **Exit code**: `0` = success; failures exit `1`–`7` by kind (see Errors). A partially applied write (some fields ignored by the backend) still exits `0` with a warning on stderr.
- **stdout** carries only the result: pretty-printed JSON in `-o json`, or compact JSON Lines in `-o jsonl`. JSONL is root-aware: top-level arrays (`i s`, `p ls`, `i comments`, `i history`) print one element per line (empty array prints nothing); single objects print on one line. Nested arrays remain inside their line. `completions` rejects `-o jsonl`.
- **stderr** carries ALL diagnostics — warnings, pagination hints, progress, and errors (one JSON object on a single line in JSON/JSONL mode). Never parse stdout for error objects; check the exit code and read stderr.

## Agent output (default, `-o agent`)

`agent` is the default output format in `track` v3.0: compact text written for AI agents with no color, no decoration, and explicit completeness footers. Pass `-o text` or set `TRACK_OUTPUT=text` for human-oriented colored text (`TRACK_OUTPUT` overrides the default when `-o` is omitted; an explicit `-o` always wins, and empty or unknown values are ignored).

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
Components: TLS, Auth | Story Points: 3
project: PROJ | labels: networking | created: 2026-05-01 | updated: 2026-05-01
body:
Reproduces when `SSL_CERT_FILE` is set.
```
When `body_lossy` is `true`, the body heading reads: `body (lossy markdown projection; prefer --append-body on update):`.

Write acknowledgement (`track i u ...`, `i start`, `i done`, `i new`):
```text
updated PROJ-123  Fix login timeout under proxy | status: Done [done] | priority: Major | assignees: jdoe | Components: TLS, Auth
```

| Command | Agent output |
|---------|--------------|
| `issue search` | TSV rows with header `# key\tstage\tstatus\tpriority\tassignee\ttitle`, then completeness footer |
| `issue get` | Key + title, core metadata line, attributes line, project/labels/dates line, then full body |
| `issue get --full` | Same, plus `Relations:` (`[id] kind -> target_key`) and `Comments (N):` |
| `issue create` / `update` / `start` / `done` | Single-line acknowledgement showing final status, stage, and set fields |
| `issue comments`, `project fields`, batch results | One compact line per item |
| `article list` / `search` | One line per document without body (`article get` prints full body), plus completeness footer |
| `context` | `track prime` briefing (plus unresolved items TSV when `--include-issues`) |
| everything else | Uncolored plain text |

## Errors

Failures print up to three lines on stderr and exit with a code that names the kind:

```text
Error: Unknown field 'Prio'. Did you mean 'Priority'? Available fields: Status, Priority, Type
Code: unknown_field
Hint: `track prime` lists this project's fields and their values; --no-validate sends the fields as given.
```

With `-o json` or `-o jsonl`, stderr receives one single-line JSON object:
`{"error": {"code": "...", "message": "...", "hint": "...", "retryable": false}}`.
`--error-format text|json` (or `TRACK_ERROR_FORMAT`) overrides explicitly.

| Exit | Meaning | Codes |
|------|---------|-------|
| 0 | Success (partially applied writes emit `⚠ Warning:` on stderr) | |
| 1 | Any other failure | `api`, `parse`, `io`, `pagination_stalled`, `error` |
| 2 | Usage: command line did not parse | (clap's own message) |
| 3 | Not found | `issue_not_found`, `project_not_found`, `not_found`, `template_not_found`, `unknown_topic` |
| 4 | Not allowed or not configured | `auth`, `permission`, `not_configured`, `token_refused` |
| 5 | Refused as given: fix the command | `unknown_field`, `invalid_value`, `read_only_field`, `invalid_state`, `invalid_input`, `select_no_match`, `unsupported`, `unsupported_filter`, `conflict` |
| 6 | Some items of a batch failed | `partial_failure` |
| 7 | Retryable: run again later | `network`, `rate_limited`, `server` |

| Code | Meaning |
|------|---------|
| `auth` | Token was rejected |
| `permission` | Token is valid but lacks permission |
| `issue_not_found`, `project_not_found`, `not_found` | Resource missing or invisible; `project_not_found` suggests the nearest cached project key |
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
