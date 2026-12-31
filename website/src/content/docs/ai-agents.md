---
title: For AI Agents
description: Using track, one command-line interface to project management and issue tracking tools, inside AI coding sessions — JSON output, context aggregation, batch operations, and agent skills.
---

`track` wraps the APIs of common project management and issue tracking tools
behind one command-line interface. It is built to be driven by AI coding
assistants (Claude Code, Cursor, and others) as well as humans. This page
summarizes the agent-friendly features. For the exhaustive guide, see
[`docs/agent_guide.md`](https://github.com/OrekGames/track-cli/blob/main/docs/agent_guide.md)
in the repository.

## JSONL output (`-o jsonl`)

Every command (except `completions`) supports machine-readable JSON Lines via
`-o jsonl` (or `--format jsonl` / `TRACK_OUTPUT=jsonl`). Single-object commands
emit one compact JSON line; list commands and `issue inspect` stream one compact
JSON object per line (and 0 lines when empty). Search queries on this page are
written in YouTrack's syntax; see [Query Syntax](/track-cli/query-syntax/) for
what each service accepts:

```bash
track -o jsonl PROJ-123
track -o jsonl i s "project: PROJ #Unresolved" --all
```

For existing automation, see [upgrading scripts from Track 2](/track-cli/commands/#upgrading-scripts-from-track-2).
In particular, use `key` and `title` for `issue get` and `issue search`, and keep
`success` and `code` when projecting `issue inspect` results.

## Session briefing

`track prime` is the cheapest way to make an agent accurate. It prints the
project's real state names, required fields, enum values, assignable users,
tags and query templates in a few hundred tokens, entirely from the local
cache:

```bash
track prime                # Compact briefing: states, required fields, values, users, templates
track prime -p PROJ        # Brief on another cached project
track prime --max-values 5 # Tighter cap per field (default 12)
track -o jsonl prime       # The same facts as 1-line JSONL
track prime --hook=claude  # For session hooks (claude, codex, cursor, antigravity, gemini, orek)
```

Long lists are cut to a cap and state how many entries were left out and
which command lists them. A cache older than a day gets a warning line, and so
does one written for another instance (a changed URL, a committed
`.tracker-cache/`), whose data is not shown. Run `track cache refresh` once to
populate the cache.

With `--hook` the command is safe to run at the start of every agent session:
it prints only an empty `{}` unless the current directory has its own
`.track.toml`, and it never fails.

## Context aggregation

`track context` returns, in a single call, everything an agent needs to reason
about the selected service (or one project in it): projects, custom fields
(with enum values), assignable users, the selected workflow pack (if configured), query
templates (pack queries first, then unshadowed built-ins), workflow hints
(valid state transitions), issue counts, and recently accessed issues.

```bash
track context                  # Aggregated context (compact text)
track context --project PROJ   # Scope to one project
track -o jsonl context         # 1-line JSONL for parsing
track context --include-issues # Include unresolved issues
```

The JSONL payload reports how old its data is (`cache_updated_at`,
`cache_age_seconds`, `stale`) and, where the service reports it, the
`current_user` the token belongs to.

A local cache backs this for fast, low-API-cost lookups:

```bash
track cache refresh --if-stale 1h
track cache status
```

**Cached lookups.** Commands that need a project's id or schema to build a write take
them from the cache when it holds an answer no older than 24 hours, and write back what they
had to fetch. After one `track cache refresh`, a validated `issue create` is a single request,
and so is `issue start`. A cached "no" is never final: before an unknown field or invalid value
becomes an error, the schema is fetched once more from the service, and a cached project id the
service turns down (the project was deleted and recreated) is looked up again before the write
fails. Commands that exist to read (`project fields`, `project list`, `tags list`, `issue get`)
always fetch what they show from the service, and `project fields` and `tags list` refresh the cache
with what they read.

| Control | Effect |
|---------|--------|
| `--no-cache` or `TRACK_NO_CACHE=1` | Answer every lookup from the service (`0`, `false`, `off` or empty leave the cache on). Changes a command makes, such as a new tag or project, still reach the cache |
| `TRACK_SCHEMA_TTL=7d` | How long a cached schema or project id is trusted (default `24h`) |
| `TRACK_CACHE_DIR=<path>` | Use this directory as the cache, instead of the project or global one |

**2-file flat JSON cache (`version: 4`).** The cache lives in `.tracker-cache/<backend>/` (or
`~/.tracker-cli/cache/<backend>/`), where `<backend>` is the service's name as `track` spells it
(`youtrack`, `jira`, `github`, `gitlab` or `linear`). Each backend directory stores only two flat
JSON files: `snapshot.json` (projects, schemas, labels, link types, docs) and `runtime.json`
(resolved project keys and recent items LRU). Files from older cache versions or another instance
scope are ignored and rebuilt on `track cache refresh`.

Use `track workflow list` to inspect the selected backend's templates offline.
The built-ins use portable `FilterSpec` predicates. A search fails explicitly if
the backend cannot express a required filter. For example, GitHub has no native
priority filter. Use the repository's priority label when one is available.

## Capability audit

Run `track doctor` at session start when you need to know which operations you
can rely on with the selected service and your token. It audits the selected
service, or every configured service with `--all-backends`, and reports
per-check statuses in compact text or JSONL.

```bash
track doctor -o jsonl
track doctor --all-backends -o jsonl
track doctor --all-backends --strict
```

`config test` is only a single connectivity probe. `doctor` checks practical
capabilities such as issue search/read, comments, links, field schema, field
admin, wiki pages (the `articles` check), and local write validation. It never
changes anything on the service; `--write-check` validates payloads against the
fetched schema only.

## Batch operations

Operate on many issues in one command — ideal for agents applying a plan:

```bash
track i u PROJ-1,PROJ-2,PROJ-3 --field "Priority=Major"  # Batch update
track i start PROJ-1,PROJ-2,PROJ-3                        # Batch start
track i done PROJ-1,PROJ-2 --state Done                   # Batch complete
track i del PROJ-1,PROJ-2,PROJ-3                          # Batch delete (not on GitHub)
```

### Batch inspect before acting

Use `track issue inspect` when an agent needs reliable context for many issues
before making decisions. It is intended for backlog audits, phase summaries,
parent/subtask verification, recent-comment review, and preflight checks before
bulk updates.

```bash
# Capture specific issues with comments and links (compact text or streaming JSONL)
track i ix PROJ-1,PROJ-2,PROJ-3 --include comments,links
track i ix PROJ-1,PROJ-2,PROJ-3 --include comments,links -o jsonl

# Inspect a query-selected backlog slice
track i ix --query "project: PROJ #Unresolved" --all --include comments,links -o jsonl

# Read issue IDs from stdin, e.g. a list another program wrote
track i ix --ids - --include all -o jsonl < ids.txt
```

In `-o text`, inspect prints `---`-separated detail blocks ending with
`# inspected N (S ok, F failed)`. With `-o jsonl`, check `success` on each
line. A failed lookup carries `key`, `error` and `code`. With `--strict`,
any failures cause exit 6 after all results are emitted. The
`--include` flag adds comments, links, subtasks or history. Unsupported
sections appear in `warnings`. Fetch failures become per-item errors.

### Plan files (`track apply`)

Use `track apply` for a version 3 JSON plan of creates, patches, transitions,
comments, links, unlinks and deletes. Real deletes also require
`--allow-delete`. Check the plan with `--dry-run` and use `--resume` to keep
a journal. Track 3 rejects version 1 plans and journals. [Reconcile partial
writes before migrating](/track-cli/commands/#migrating-apply-plans) to avoid
duplicate creates. Run `track guide apply` for the schema and examples.

## Avoiding shell-escaping problems

When content is complex (multi-line, special characters), read it from a file or
stdin instead of inlining it:

```bash
track i new -p PROJ -s "Title" --body-file ./body.md   # "-" reads from stdin
track i cmt PROJ-123 --body-file ./comment.md
```

## Agent setup

```bash
track agent install                  # For you: every supported tool, in your home directory
track agent install --scope project  # For the team: writes into this repository (commit the result)
track agent install --tools orek,claude   # Only the tools you name
track agent status                   # What is installed, per tool, for you and for this directory
track agent uninstall [--scope project] [--tools ...]
```

Each tool gets what its own documentation says it reads, and nothing it does not:

| Tool | Skill (user / project) | Session-start hook (user / project) | Instructions |
|------|------------------------|-------------------------------------|--------------|
| Orek.ai | Orek's user config `skills/` / `.orek/skills/` | none yet: the hook is ready for when Orek.ai ships session hooks | `AGENTS.md` (project) |
| Claude Code | `~/.claude/skills/` / `.claude/skills/` | `~/.claude/settings.json` / `.claude/settings.json` | `~/.claude/CLAUDE.md`; `@AGENTS.md` import in an existing `CLAUDE.md` |
| Codex | `~/.agents/skills/` / `.agents/skills/` | `$CODEX_HOME/hooks.json` / `.codex/hooks.json` | `$CODEX_HOME/AGENTS.md`; `AGENTS.md` |
| Cursor | `~/.agents/skills/` / `.agents/skills/` | `~/.cursor/hooks.json` / `.cursor/hooks.json` | `AGENTS.md` (project) |
| Antigravity | `~/.gemini/config/skills/` / `.agents/skills/` | `~/.gemini/config/hooks.json` / `.agents/hooks.json` | `~/.gemini/GEMINI.md`; `AGENTS.md` |
| Gemini CLI | `~/.agents/skills/` / `.agents/skills/` | `~/.gemini/settings.json` / `.gemini/settings.json` | `~/.gemini/GEMINI.md`; `@./AGENTS.md` import in an existing `GEMINI.md` |
| Copilot | `~/.copilot/skills/` (user only) | not installed | not installed |

Orek's user config folder is `$OREK_HOME/config/` when that is set, else
`~/Library/Application Support/orek-ai/` (macOS), `$XDG_CONFIG_HOME/orek-ai/` or
`~/.config/orek-ai/` (Linux), or `%APPDATA%\orek-ai\config\` (Windows).

- **The session-start hook** runs `track prime --hook=<tool>` when a session starts, and again
  after it is cleared or compacted where the tool supports that. In a directory with its own
  `.track.toml` it hands the project briefing to the agent in that tool's hook format; anywhere
  else it adds nothing. It reads the session's folder from the hook input, so it briefs the
  project the agent opened.
- **Compact text by default.** Compact uncolored text (`-o text`) is `track`'s unconditional
  default output format, so `track agent install` and session hooks manage only skills, hooks,
  and instruction blocks — no `TRACK_OUTPUT` environment variable or Codex `config.toml` edits
  are needed.
- **Codex** runs a hook only after you trust it: open `/hooks` in Codex once.
- **Cursor** also runs Claude Code's hooks. When both are installed, the Claude Code one stays
  quiet inside Cursor so the briefing arrives once.
- **The skill** is a core of under 6 KB (commands, output modes, error handling, the traps) and
  one reference per topic that an agent reads only when it needs it. Tools that share a folder
  share one copy. `track guide <topic>` prints the same references from the binary.
- **The instructions block** tells the agent to run `track prime` before issue work. It is
  static, so it never goes stale; the user-level one applies only in projects with a
  `.track.toml`. A `CLAUDE.md` or `GEMINI.md` that already exists gets an import of `AGENTS.md`
  rather than a second copy.
- Files are edited in place: key order, permissions and everything already in them are kept,
  and a symlinked settings file stays a link to the file that is edited. A file that is not plain
  JSON (Gemini CLI allows comments) is left untouched and reported under its tool; everything
  else is still installed, and the command exits 6.
- `uninstall` removes only what `install` added (and any file or folder it created, once empty).
  With `--tools`, a skill folder or instructions block another tool still reads (`AGENTS.md`,
  `GEMINI.md`, `~/.agents/skills`) is kept, and the output says which tools read it.
- `--skills-only` and `--hooks-only` install one half. `track init --skills` still works and
  installs the skills for you.

Credentials stay in `.track.toml` or environment variables; nothing here touches them.

## Workflow packs

A `[workflow_pack]` in `.track.toml` defines local query templates
(`ready`, `blocked`, …) that overlay cached built-ins at command time. Pack
queries are not written into `.tracker-cache/`. `-T` / `--template` matches the
pack first; a colliding built-in name is a `workflow validate` warning, not an
error.

```bash
track workflow list       # Queries that apply here, read offline
track workflow show       # Selected pack + source (repo / user / explicit)
track workflow validate   # Schema, names, and shadows_builtin warnings
track i s -T ready -p PROJ
```

`track context` includes the pack with unexpanded queries and marks pack
templates as higher precedence. An invalid pack fails pack-consuming commands
(`issue search -T`, `workflow *`) instead of silently falling back to built-ins.
Cached built-ins belong to one service: the cache records which service it was
written for, and `workflow list` / `-T` resolution only use templates for the
selected service — a cache refreshed for another service is ignored, not mixed
in.

## Compact text output (default, `-o text`)

`text` (`-o text` or `TRACK_OUTPUT=text`) is the default output format: compact uncolored plain
text written for both AI agents and humans, with zero ANSI decoration and explicit completeness
footers. Pass `-o jsonl` or set `TRACK_OUTPUT=jsonl` for compact JSON Lines (`TRACK_OUTPUT` sets
the format when `-o` is omitted; an explicit `-o` always wins).

```
$ track i s --stage todo,in_progress --limit 2
# key	stage	status	priority	assignee	title
DEMO-1	todo	Open	Normal	jdoe	Implement user authentication
DEMO-2	in_progress	In Progress	High	-	Fix login timeout
# 2 shown of 57; more may exist: --skip 2, or --all for everything
```

| Command | Compact text output (`-o text`) |
|---------|---------------------------------|
| `issue search` | TSV rows (`# key\tstage\tstatus\tpriority\tassignee\ttitle`), then a `# N shown, ...` footer |
| `issue get` | Key and title, `status:` line, optional `fields:` line, `meta:` line, then 2-space indented `body:` |
| `issue get --full` | Same, plus `relations (N):` (`[kind] id -> target_key`), `subtasks (N):`, and `comments (N):` (indented) |
| `issue inspect` | `---`-separated item detail blocks, ending with `# inspected N (S ok, F failed)` |
| `issue create` / `update` / `start` / `done` | 1-line `<verb> <key> ...` receipt showing final status/stage and set fields |
| `issue comments`, `project fields`, `project list`, `tags list` | TSV rows or indented comment blocks with `# N shown, ...` completeness footer |
| `article list` / `search` (also `wiki list` / `search`) | TSV rows without body (`article get` prints full 2-space indented `body:`), then completeness footer |
| `context` | The `track prime` briefing (plus unresolved items TSV when `--include-issues`) |

It is typically a third to a fifth of the size of JSONL for the same data.

## Selecting fields (`--select`)

`--select` keeps only the listed fields of whatever JSONL a command prints: comma-separated
dotted paths, on any command, with `-o jsonl`. Paths walk into nested arrays, so they work on
the `--full` envelope and streaming `inspect` lines too.

```bash
track -o jsonl i s --stage in_progress --select key,title,status.stage,status.name,priority,assignees.handle,attributes.Components.value
track -o jsonl PROJ-1 --full --select item.key,item.status.stage,comments.items.body
track -o jsonl p ls --select key,name
```

- `attributes.<Name>.value` reads a custom attribute by name (matched **case-insensitively**,
  emitting the canonical key). Quote a name that holds `.` or `,`:
  `attributes."Story Points".value`.
- Selecting a child on a nullable object field (`priority.name`, `parent.key`, `author.handle`)
  projects `null` when that object is `null`.
- A path missing from one record is omitted from that record.
- A selection that matches nothing at all is an error (`select_no_match`, exit 5), not `{}`.
  After a write (create, update, delete, comment, ...) it is a warning on stderr instead: the
  write is done, so the command prints its whole JSONL output and exits 0.
- Text output (`-o text`) rejects the flag.

In `-o text`, search and list commands put a `# ...` verdict on the last line of stdout (`complete`,
the next `--cursor` or `--skip` value, or `cut at TRACK_MAX_RESULTS=...`). In `-o jsonl`, stdout
stays pure JSONL (one JSON object per line), and a `warning:` line goes to stderr when `--all` hits
`TRACK_MAX_RESULTS`.

`issue start` / `issue complete` JSONL reports:
`{"success": true, "id": "10234", "key": "PROJ-123", "action": "completed", "requested": {"stage": "done"}, "status": {"name": "Done", "stage": "done"}}`.

## Errors

A failure prints up to three lines on stderr and exits with a code that names its kind:

```
Error: Unknown field 'Prio'. Did you mean 'Priority'? Available fields: State, Priority, Type
Code: unknown_field
Hint: `track prime` lists this project's fields and their values; --no-validate sends the fields as given.
```

`Code:` is a short, stable name to branch on; `Hint:` is the next step, when one is known.
With `-o jsonl` the error defaults to one JSON object on one line of stderr instead:
`{"error": {"code", "message", "hint", "retryable"}}`. `--error-format text|json` (alias `jsonl`,
or `TRACK_ERROR_FORMAT`) chooses explicitly. `retryable` is true when the same command may work
if run again later.

The exit code says what kind of failure it was:

| Exit | Meaning | Codes |
|------|---------|-------|
| 0 | Success (a write the service only partly applied still exits 0, with a warning on stderr) | |
| 1 | Any other failure | `api`, `parse`, `io`, `pagination_stalled`, `error` |
| 2 | The command line did not parse | (clap's own message) |
| 3 | Not found | `item_not_found`, `project_not_found`, `not_found`, `template_not_found`, `unknown_topic` |
| 4 | Not allowed or not set up | `auth`, `permission`, `not_configured`, `token_refused` |
| 5 | Refused as given: fix the command | `unknown_field`, `invalid_value`, `read_only_field`, `invalid_state`, `invalid_input`, `select_no_match`, `unsupported`, `conflict` |
| 6 | Some items of a batch failed | `partial_failure` |
| 7 | Retryable: run it again later | `network`, `rate_limited`, `server` |


| Code | Meaning |
|------|---------|
| `auth` | The token was rejected |
| `permission` | The token is valid but may not do this |
| `item_not_found`, `project_not_found`, `not_found` | No such issue, project or other resource (or the token cannot see it). `project_not_found` names the closest cached project key |
| `unknown_field`, `invalid_value`, `read_only_field` | Field validation failed; the message lists what is valid |
| `invalid_state` | `issue start` / `complete` asked for a state the project does not have |
| `template_not_found` | No such `-T` template, or it does not apply to this project |
| `unknown_topic` | `track guide` has no such topic; the message lists the topics |
| `select_no_match` | `--select` paths are not in this command's JSON (a read; after a write it is a warning) |
| `not_configured`, `token_refused` | No usable config, or a repository config tried to redirect the token |
| `invalid_input`, `unsupported`, `conflict`, `api` | The service refused the request, or track does not support it for this service |
| `rate_limited`, `server`, `network` | Retryable: the service is rate limiting, failing or unreachable |
| `parse`, `pagination_stalled`, `io` | An unexpected response or a local file problem |
| `error` | Anything else |

Per-issue failures in batch results (`issue update A,B`, `issue inspect`) carry the same
`code` beside their `error` text.

## Workflow hints

State names and transitions differ between services, and often between projects.
`track context` and `track prime` report each state field's states, in order, as
workflow hints so an agent can move an issue through its lifecycle correctly
without hardcoding state names.
