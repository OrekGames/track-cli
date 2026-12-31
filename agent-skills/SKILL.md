---
name: track
description: Use the `track` CLI to read and change issues in YouTrack, Jira, GitHub, GitLab or Linear. Covers the command grammar, output modes, error codes and traps; backend details load on demand.
user-invokable: true
disable-model-invocation: false
---

# track

`track` v3.0 is one CLI for five issue trackers. The project's `.track.toml` picks the backend; `-b <backend>` overrides it per command.

## First: get the project's facts

```bash
track prime
```

It prints, from the local cache, the real status names, stages, fields required on create, enum values, assignable users, labels, `-T` templates, and link types. Use those names; do not guess them. If it says there is no cache, run `track cache refresh` once. A session hook may already have printed it.

## Commands

| Task | Command |
|------|---------|
| Read an item | `track PROJ-123 --full` (numeric ids: `track i g 42 --full`) |
| Search (structured) | `track i s --stage todo,in_progress [--priority high] [--assignee me] [--label bug]` |
| Search (native / template) | `track i s "<query>"` or `track i s -T <template>` (`--limit N`, `--skip N`, `--cursor C`, `--all`) |
| Create | `track i new --title "Title" [-p PROJ] [--kind Bug] [--field Name=Value]... [--label L]... [--parent KEY]` |
| Update | `track i u KEY[,KEY...] [--title ...] [--append-body "..."] [--field Name=Value]... [--status S\|--stage G]` |
| Start / finish | `track i start KEY [--status S]` · `track i done KEY [--status S]` |
| Comment | `track i cmt KEY -m "text"` · list: `track i comments KEY --all` |
| Link / unlink | `track i link SRC DST [-t relates_to\|blocks\|duplicates\|parent_of\|child_of]` · `track i ul SRC REL_ID` |
| Many items at once | `track i ix KEY,KEY --include comments,links,subtasks,history` |
| Projects, schema, labels | `track p ls` · `track -o jsonl p f PROJ` · `track t ls` |
| Long text | `--body-file FILE` (`-` reads stdin) on create, update, comment |

Canonical flags have aliases (`--summary`/`-s`, `--description`/`-d`, `--state`, `--tag`/`-t`). `track <command> -h` lists a command's own options.

## Output

- Default (`text`, `-o text` / `TRACK_OUTPUT=text`): compact uncolored plain text. TSV lists with `# key\tstage\tstatus\tpriority\tassignee\ttitle` headers and `# N shown, ...` footers; detail blocks with `status:`/`fields:`/`meta:` and 2-space indented `body:`/`comments:`; 1-line `<verb> <key> ...` write receipts.
- `-o jsonl` (`TRACK_OUTPUT=jsonl`): compact JSON Lines — 1 JSON object per line (single-object commands emit 1 line; list commands and `issue inspect` stream 1 object per line). Add `--select key,title,status.stage,status.name,priority,assignees.handle,attributes.Components.value` to project fields (`attributes.<Name>.value` is case-insensitive).
- stdout carries only the result (`-o text` includes `# ...` completeness/page footers; `-o jsonl` keeps stdout pure JSONL and writes warnings/errors to stderr).
- Exit code 0 is success; 3 not found, 4 not allowed, 5 fix the command, 6 part of a batch failed, 7 retry later, 1 anything else. Failures print `Error:`, `Code:` and `Hint:` on stderr (1-line JSON `{"error": ...}` when `-o jsonl` is active). Follow the hint.

## Rules that prevent mistakes

1. Use `key` (`PROJ-123` or `42` on GitHub/GitLab) in commands, never the internal `id`.
2. Field names and values are validated before writes. `unknown_field` and `invalid_value` errors list valid choices; fix the command rather than retrying unchanged. `--dry-run` checks without writing.
3. Transitions run before field patches during `i u` so an invalid transition fails before mutating any field values. `i start` / `i done` target `in_progress` / `done` stages; if ambiguous, pass `--status "<name>"`.
4. Searches return 20 items by default; `i comments` returns 10. A full page is not complete: read the `# ...` footer (`-o text`) and use `--cursor`, `--skip`, or `--all`.
5. When `body_lossy` is `true` (e.g. Jira ADF), prefer `--append-body` or `{"append": "..."}` in `apply` to avoid losing rich markup.
6. Partially applied writes still exit 0 with `warning:` on stderr. Read stderr after every write.
7. Check `status.stage` (`triage|todo|in_progress|blocked|review|done|canceled`) for closedness (`done`/`canceled`), not `resolved_at` (which can be `null` on finished items).
8. GitHub and GitLab use numeric keys (`42`); use `--status`/`--stage`, `--assignee`, `--label`, and `--milestone` (not `--field`). On GitHub, `not_planned` / `canceled` closes with `state_reason: not_planned`; on GitLab, `canceled` closes the issue.
9. Do not run `track config trust` or pass `--token`; credentials belong to the user.
10. If output looks canned, check that `TRACK_MOCK_DIR` is unset. Offline scenario evaluation lives on `track-agent` (`evaluate`, `status`, `clear`).

## References

Read the one that matches the task. Each file lives in `references/` beside this one; `track guide <topic>` prints the same text.

| Topic | Read when |
|-------|-----------|
| `youtrack`, `jira`, `github`, `gitlab`, `linear` | That backend's native query syntax, key format, setup or limits |
| `queries` | Structured `FilterSpec`, native queries, `-T` templates and workflow packs |
| `issues` | Attachments, raw v3 JSON payloads, batches, pagination, validation modes |
| `json` | Parsing `-o jsonl`: `WorkItem`, history, streaming `inspect`, `--select` |
| `output` | Exact 2-format contract (`-o text` / `-o jsonl`), stdout/stderr, every error code |
| `apply` | Ordered, dependent writes in a `version: 3` declarative plan |
| `articles` | Knowledge base and wiki pages |
| `admin` | Projects, labels, YouTrack fields/bundles, link types, all aliases |
| `config` | Setup, env vars, `track doctor`, config trust |
| `cache` | 2-file flat JSON cache (`v4`), read-through lookups, `track context`, `track-agent` |
