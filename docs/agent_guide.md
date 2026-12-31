# Track CLI - Agent Guide

> **For AI agents**: Quick reference for programmatic issue tracking. Optimized for fast context retrieval and command generation.

## Quick Context

| Aspect | Details |
|--------|---------|
| **Binary** | `track` (or `target/release/track` if not installed) |
| **Backends** | YouTrack (default), Jira (`-b jira`/`-b j`), GitHub (`-b github`/`-b gh`), GitLab (`-b gitlab`/`-b gl`), Linear (`-b linear`/`-b lin`) |
| **Output** | Compact plain text (default, `-o text` / `TRACK_OUTPUT=text`) or compact JSON Lines (`-o jsonl` / `TRACK_OUTPUT=jsonl`, 1 JSON object per line with `--select`) |
| **Config** | `.track.toml` (project), `~/.tracker-cli/.track.toml` (global), env vars, or CLI flags |
| **Cache** | `.tracker-cache/` (project) or `~/.tracker-cli/cache/` (global) - run `track cache refresh` for context |
| **AI Context** | `track context` - aggregated context in single command |

## Backend Comparison

| Feature | YouTrack | Jira | GitHub | GitLab | Linear |
|---------|----------|------|--------|--------|--------|
| **Flag** | `-b youtrack` / `-b yt` (default) | `-b jira` / `-b j` | `-b github` / `-b gh` | `-b gitlab` / `-b gl` | `-b linear` / `-b lin` |
| **Auth** | Bearer token | Basic Auth (email + API token) | Bearer token (PAT) | Private token | Personal API key (`Authorization: <key>`) |
| **Query** | `project: PROJ #Unresolved` | `project = PROJ AND resolution IS EMPTY` (JQL) | `is:open label:bug` (GitHub search) | `state=opened&labels=bug` (filter params) | `project: ORE #Unresolved label:Bug` |
| **Knowledge Base** | Yes (`article` commands) | Yes via Confluence (`article` commands) | No | No | No |
| **Project Creation** | Yes | No (admin only) | No | No | No (teams are projects) |
| **Issue Delete** | Yes | Yes | No (close instead) | Yes | Yes (recoverable delete) |
| **Issue Links** | Yes | Yes | No (use `#number` references) | Yes | Yes |
| **Subtasks** | Yes | Yes | Yes (sub-issues API) | Yes (GraphQL API) | Yes (`parentId`) |

## Configuration

**Preferred**: Use a `.track.toml` config file. Avoid passing `--url`/`--token` as CLI flags — those are a last resort for one-off commands.

**Priority** (highest wins): CLI flags → env vars → local `.track.toml` → global `~/.tracker-cli/.track.toml`

A local `.track.toml` that sets a backend URL without its token cannot redirect
your own token there: commands fail with `Refusing to send your <backend> token
to <host>`. Only the user should allow it, with `track config trust`; to use
your own configuration instead, pass `--config ~/.tracker-cli/.track.toml`.

### Config File (`.track.toml`) — Recommended

Place in your project directory for per-project config, or at `~/.tracker-cli/.track.toml` for global defaults. Created automatically by `track init`.

**YouTrack**:
```toml
backend = "youtrack"
url = "https://youtrack.example.com"
token = "perm:xxx"
default_project = "PROJ"
```

**Jira**:
```toml
backend = "jira"
url = "https://your-domain.atlassian.net"
email = "you@example.com"
token = "your-api-token"
```

**GitHub**:
```toml
backend = "github"

[github]
token = "ghp_xxxxxxxxxxxx"
owner = "your-org"
repo = "your-repo"
api_url = "https://api.github.com"
```

**Note**: GitHub requires both `owner` and `repo`. `track init --backend github --project owner/repo` validates the repository and writes `github.owner`, `github.repo`, `github.token`, and `github.api_url`.

**GitLab**:
```toml
backend = "gitlab"

[gitlab]
token = "glpat-xxxxxxxxxxxx"
url = "https://gitlab.com/api/v4"
project_id = "12345"
# namespace = "your-group"
```

**Note**: GitLab URL should include the `/api/v4` path. `track init --backend gitlab --project group/project` validates and resolves the project, then writes the numeric `gitlab.project_id`.

**Linear**:
```toml
backend = "linear"
default_project = "ORE" # Linear team key/name/id

[linear]
token = "lin_api_xxxxxxxxxxxx"
url = "https://linear.app/your-workspace" # used by `track open`
# api_url = "https://api.linear.app/graphql" # default
# default_team = "ORE" # optional alias for default_project
# default_linear_project = "Track CLI" # optional issue Project association
```

**Note**: Linear exposes teams as `track` projects. Native Linear projects are issue associations set with `--field "Project=Track CLI"` or `linear.default_linear_project`.

**Link type mappings** (optional — override default canonical-to-native name mappings):
```toml
[jira.link_mappings]
blocks = "Requires"
blocked_by = "Requires"

[linear.link_mappings]
design-related = "similar"
```

**Workflow pack** (optional — repo-local query templates that overlay cached built-ins):
```toml
[workflow_pack]
name = "Orek backlog"
description = "Project-local views for backlog work."
default_project = "PROJ"

[[workflow_pack.queries]]
name = "ready"
description = "Issues ready for implementation."
query = "project: {PROJECT} #Unresolved State: {Ready}"

[[workflow_pack.queries]]
name = "blocked"
description = "Issues blocked by dependencies."
query = "project: {PROJECT} #Unresolved tag: blocked"
```

Query names are lowercase snake_case (`^[a-z][a-z0-9_]*$`). Only exact `{PROJECT}` is substituted (`--project`, then pack `default_project`, then config `default_project`). One pack is selected whole: `--config` / `TRACKER_CONFIG`, else `./.track.toml`, else `~/.tracker-cli/.track.toml`; a project pack shadows the global one. Pack queries win over cached built-ins on name collision; `track workflow validate` warns `shadows_builtin`. An invalid pack fails `-T` search and `workflow` commands (no silent built-in fallback). Packs are not written into `.tracker-cache/`. Cached built-ins are backend-scoped: the cache records the backend that wrote it, and `workflow list` / `-T` resolution only use templates matching the selected backend (a cache refreshed for another backend is ignored, not leaked).

```bash
track workflow list                 # Pack queries, then unshadowed built-ins
track workflow show                 # Selected pack + source (repo/user/explicit)
track workflow validate             # Offline; collision is a warning
track i s -T ready -p PROJ          # Uses the pack query when defined
```

### Quick Setup with `track init`

Creates a `.track.toml` in the current directory:

Project configs can contain API tokens. When a `.gitignore` exists in the
current directory, local `track init` adds `.track.toml` and `.tracker-cache/`
automatically. If the project has no `.gitignore`, add those entries before
committing.

```bash
track init --url https://youtrack.example.com --token YOUR_TOKEN --project PROJ
track init --url https://company.atlassian.net --token API_TOKEN --backend jira --email you@example.com
track init --url https://api.github.com --token ghp_TOKEN --backend github --project owner/repo
track init --url https://gitlab.com/api/v4 --token glpat-TOKEN --backend gitlab --project group/project
track init --url https://linear.app/your-workspace --token lin_api_TOKEN --backend linear --project ORE
```

### Install Agent Skills

```bash
# Install skills only (no config required)
track agent install    # Skills, session-start hooks and instructions for every supported tool
track init --skills    # The skills only

# Combine with config init
track init --url https://youtrack.example.com --token YOUR_TOKEN --skills
```

This installs the same `track` skill for Orek.ai, Claude Code, Codex, Cursor,
Antigravity, Gemini CLI and GitHub Copilot, one copy per folder they read:

| Agent | Installed path |
|-------|----------------|
| Orek.ai | Orek's user config folder, `skills/track/` |
| Claude Code | `~/.claude/skills/track/` |
| Codex, Cursor, Gemini CLI | `~/.agents/skills/track/` |
| Antigravity | `~/.gemini/config/skills/track/` |
| GitHub Copilot | `~/.copilot/skills/track/` |

Each holds `SKILL.md` plus `references/`. Orek's user config folder is `$OREK_HOME/config/`,
else `~/Library/Application Support/orek-ai/` (macOS), `~/.config/orek-ai/` (Linux) or
`%APPDATA%\orek-ai\config\` (Windows).

The installed skill is guidance only. It does not store tracker credentials;
tokens remain in `.track.toml`, environment variables, or CLI flags.

### Environment Variables (alternative)

Environment variables override config file values. Use for CI/CD or when you don't want credentials in a file.

```bash
# YouTrack
export YOUTRACK_URL=https://youtrack.example.com
export YOUTRACK_TOKEN=perm:xxx

# Jira
export JIRA_URL=https://your-domain.atlassian.net
export JIRA_EMAIL=you@example.com
export JIRA_TOKEN=your-api-token

# GitHub
export GITHUB_TOKEN=ghp_xxxxxxxxxxxx
export GITHUB_OWNER=your-org
export GITHUB_REPO=your-repo
# export GITHUB_API_URL=https://github.example.com/api/v3  # GitHub Enterprise

# GitLab
export GITLAB_TOKEN=glpat-xxxxxxxxxxxx
export GITLAB_URL=https://gitlab.com/api/v4
export GITLAB_PROJECT_ID=12345
# export GITLAB_NAMESPACE=your-group

# Linear
export LINEAR_TOKEN=lin_api_xxxxxxxxxxxx
export LINEAR_URL=https://linear.app/your-workspace
export LINEAR_DEFAULT_TEAM=ORE
# export LINEAR_API_URL=https://api.linear.app/graphql
# export LINEAR_DEFAULT_PROJECT="Track CLI"
```

### Switching Backends

```bash
# Set default backend persistently
track config backend youtrack  # Switch to YouTrack
track config backend jira      # Switch to Jira
track config backend github    # Switch to GitHub
track config backend gitlab    # Switch to GitLab
track config backend linear    # Switch to Linear

# Override per-command
track -b jira PROJ-123         # Use Jira for this command only
track -b gh 42                 # Use GitHub for this command only
track -b gl 42                 # Use GitLab for this command only
track -b lin ORE-123           # Use Linear for this command only
```

### Test Connection

```bash
track config test              # Uses configured backend
track -b jira config test      # Override to test Jira
track -b gh config test        # Override to test GitHub
track -b gl config test        # Override to test GitLab
track -b lin config test       # Override to test Linear
```

### Capability Audit (`track doctor`)

`config test` only proves the URL and token can reach the tracker (a single
`list_projects` call). `track doctor` audits *practical* capabilities: it runs
a battery of non-mutating checks and reports each as `ok`, `degraded`,
`failed`, or `skipped`, so you can tell scope-specific failures apart from
dead backends before starting work.

```bash
track doctor -o jsonl                      # Audit the effective backend
track doctor --all-backends -o jsonl       # Audit every configured backend
track -b gitlab doctor -o jsonl            # Audit a specific backend
track doctor --project PROJ -o jsonl       # Use PROJ for project-scoped checks
track doctor --write-check -o jsonl        # + local write-payload validation (never mutates)
track doctor --all-backends --strict       # Non-zero exit if any check or backend failed
```

Checks: `config_valid`, `auth_connectivity`, `project_resolution`,
`issue_search`, `issue_read`, `comments_read`, `links_read`, `field_schema`,
`field_admin`, `articles`, `write_validation`.

Status meanings:

| Status | Meaning |
|--------|---------|
| `ok` | The call worked |
| `degraded` | Reachable but limited (e.g. 403 = token missing a scope, 404 = resource missing) |
| `failed` | Bad credentials, bad config, or connectivity failure |
| `skipped` | Capability not supported by the backend, or prerequisite unavailable |

Notes:
- `doctor --write-check` checks a minimal create against the project's required fields.
  It lists missing inputs and skips that check if additional fields are required.
  No write is sent. Only a real write can verify permissions and workflow rules.
- Exit code is 0 even with failures unless `--strict` is passed; under
  `--strict` any `failed` check or `failed` backend exits non-zero
  (`degraded` still exits 0).
- A backend is reported `degraded` (not `failed`) when read/search workflows
  still work despite failing checks — e.g. a token that 403s on
  `list_projects` but can still search and read issues. It rolls up `failed`
  when nothing practical works: bad credentials/config/connectivity, or a
  broken read path (e.g. every call 404s under a wrong project id).

### Config Management

```bash
# View/modify configuration
track config show              # Show current config
track config keys              # List all available config keys
track config get <key>         # Get a specific value
track config set <key> <value> # Set a specific value

# Examples
track config set backend github
track config set github.owner "myorg"
track config set github.repo "myrepo"
track config set gitlab.project_id "12345"
track config set linear.default_team "ORE"
track config get default_project
```

**Available config keys**: `backend`, `url`, `token`, `email`, `default_project`, `youtrack.url`, `youtrack.token`, `youtrack.link_mappings`, `jira.url`, `jira.email`, `jira.token`, `jira.link_mappings`, `github.token`, `github.owner`, `github.repo`, `github.api_url`, `gitlab.token`, `gitlab.url`, `gitlab.project_id`, `gitlab.namespace`, `gitlab.link_mappings`, `linear.token`, `linear.api_url`, `linear.url`, `linear.default_team`, `linear.default_linear_project`

---

## Command Reference

### Issue Operations

| Operation | YouTrack | Jira | GitHub | GitLab |
|-----------|----------|------|--------|--------|
| Get issue | `track PROJ-123` | `track -b j PROJ-123` | `track -b gh PROJ-42` | `track -b gl PROJ-42` |
| Get (JSONL) | `track -o jsonl PROJ-123` | `track -b j -o jsonl PROJ-123` | `track -b gh -o jsonl PROJ-42` | `track -b gl -o jsonl PROJ-42` |
| Get (full) | `track PROJ-123 --full` | `track -b j PROJ-123 --full` | `track -b gh PROJ-42 --full` | `track -b gl PROJ-42 --full` |
| Create | `track i new -p PROJ -s "Summary"` | `track -b j i new -p PROJ -s "Summary"` | `track -b gh i new -s "Summary"` | `track -b gl i new -s "Summary"` |
| Update | `track i u PROJ-123 --summary "New"` | `track -b j i u PROJ-123 --summary "New"` | `track -b gh i u PROJ-42 --summary "New"` | `track -b gl i u PROJ-42 --summary "New"` |
| Delete | `track i del PROJ-123` | `track -b j i del PROJ-123` | Not supported | `track -b gl i del PROJ-42` |
| Search | `track i s "project: PROJ #Unresolved"` | `track -b j i s "project = PROJ"` | `track -b gh i s "is:open label:bug"` | `track -b gl i s "state=opened"` |
| Comment | `track i cmt PROJ-123 -m "Text"` | `track -b j i cmt PROJ-123 -m "Text"` | `track -b gh i cmt PROJ-42 -m "Text"` | `track -b gl i cmt PROJ-42 -m "Text"` |
| Link | `track i link PROJ-1 PROJ-2` | `track -b j i link PROJ-1 PROJ-2` | Subtask/parent only | `track -b gl i link PROJ-1 PROJ-2` |
| Unlink | `track i ul PROJ-1 <link-id>` | `track -b j i ul PROJ-1 <link-id>` | Not supported | `track -b gl i ul #42 <link-id>` |
| History | `track i history PROJ-123` | `track -b j i history PROJ-123 --field status --since 7d` | `track -b gh i history 42` | `track -b gl i history 42` |
| Inspect (multi) | `track i ix PROJ-1,PROJ-2 --include comments,links` | `track -b j i ix --query "project = PROJ" --include all` | `track -b gh i ix 42,43 --include comments` | `track -b gl i ix 42,43 --include links` |

**GitHub/GitLab notes**:
- GitHub and GitLab use numeric issue IDs (e.g., `42`), not project-prefixed keys
- GitHub does not support deleting issues -- close them with `track -b gh i u PROJ-42 --state closed`
- GitHub issue links only support subtask/parent types (`-t subtask`, `-t parent`); for other relationships, reference issues via `#42` in comments
- GitHub project (`-p`) is implicit from the configured `owner/repo`

**Linear notes**:
- Linear issue IDs are readable identifiers like `ORE-123` or UUIDs.
- Linear teams are exposed as `track` projects (`-p ORE`).
- Linear's native Project field is set with `--field "Project=Track CLI"` or `linear.default_linear_project`.
- Unknown labels on create/update are rejected; use `track p f ORE` or `track tags list`.
- Article commands are unsupported.

### Project Operations

| Operation | YouTrack | Jira | GitHub | GitLab |
|-----------|----------|------|--------|--------|
| List | `track p ls` | `track -b j p ls` | `track -b gh p ls` | `track -b gl p ls` |
| Get | `track p g PROJ` | `track -b j p g PROJ` | `track -b gh p g owner/repo` | `track -b gl p g 12345` |
| Fields | `track p f PROJ` | `track -b j p f PROJ` | `track -b gh p f owner/repo` | `track -b gl p f 12345` |
| Create | `track p new -n "Name" -s "KEY"` | Not supported | Not supported | Not supported |
| Attach field | `track p attach-field PROJ -f <field-id> --bundle <bundle-id>` | Not supported | Not supported | Not supported |

### Custom Field Admin (YouTrack only)

| Operation | Command |
|-----------|---------|
| List fields | `track field list` or `track field ls` |
| Create field | `track field create "Name" -t enum` |
| Create field with values + attach | `track field new "Name" -t enum -p PROJ --values "Val1,Val2,Val3"` |
| List bundles | `track bundle list -t enum` |
| Create bundle | `track bundle create "Name" -t enum --values "Val1,Val2"` |
| Add bundle value | `track bundle add-value <id> -t enum --value "NewValue"` |

**Field types**: `enum`, `multi-enum`, `state`, `text`, `date`, `integer`, `float`, `period`

**Bundle types**: `enum`, `state`, `ownedField`, `version`, `build`

**State fields with resolved markers**:
```bash
track field new "Status" -t state -p PROJ --values "Open,In Progress,Done" --resolved "Done"
track bundle create "Bug Status" -t state --values "Open,Fixed,Closed" --resolved "Fixed,Closed"
```

### Article Operations (Knowledge Base)

| Operation | YouTrack | Jira/Confluence |
|-----------|----------|-----------------|
| Get | `track a g KB-A-1` | `track -b j a g 123456` |
| List | `track a ls --project PROJ` | `track -b j a ls --project 65957` |
| Search | `track a s "query"` | `track -b j a s "query"` |
| Create | `track a new -p PROJ -s "Title"` | `track -b j a new -p 65957 -s "Title"` |
| Update | `track a u KB-A-1 --summary "New"` | `track -b j a u 123456 --summary "New"` |
| Delete | `track a del KB-A-1` | `track -b j a del 123456` |
| Comments | `track a comments KB-A-1` | `track -b j a comments 123456` |
| Add comment | `track a cmt KB-A-1 -m "Text"` | `track -b j a cmt 123456 -m "Text"` |

**Note**: Knowledge base is available for YouTrack, Jira/Confluence, and GitHub/GitLab (via the repo wiki, without article comments). Linear has no knowledge base. Confluence uses numeric IDs for both pages and spaces. YouTrack uses readable IDs (e.g., `KB-A-1`).

### Command Aliases

| Full Command | Aliases |
|--------------|---------|
| `track issue` | `track i` |
| `track issue get` | `track i g` |
| `track issue create` | `track i new`, `track i c` |
| `track issue update` | `track i u` |
| `track issue search` | `track i s`, `track i find` |
| `track issue inspect` | `track i ix` |
| `track issue delete` | `track i rm`, `track i del` |
| `track issue comment` | `track i cmt` |
| `track issue comments` | `track i comments` |
| `track issue history` | `track i history`, `track i hist` |
| `track issue complete` | `track i done`, `track i resolve` |
| `track issue start` | `track i start` |
| `track issue link` | `track i link` |
| `track issue unlink` | `track i ul` |
| `track project` | `track p` |
| `track project list` | `track p ls` |
| `track project get` | `track p g` |
| `track project fields` | `track p f` |
| `track tags list` | `track t ls` |
| `track config` | `track cfg` |
| `track article` | `track a`, `track wiki` |
| `track context` | `track ctx` |
| `track field list` | `track field ls` |
| `track field create` | `track field c` |
| `track field new` | `track field setup` |
| `track bundle list` | `track bundle ls` |
| `track bundle create` | `track bundle c` |

---

## Batch Operations

Update, delete, start, or complete multiple issues in a single command using comma-separated IDs.

### Batch Update

```bash
# Update multiple issues at once
track i u PROJ-1,PROJ-2,PROJ-3 --field "Priority=Major"

# Update state for multiple issues
track i u PROJ-1,PROJ-2 --state "In Progress"

# Validate before batch update
track i u PROJ-1,PROJ-2 --field "State=Done" --validate
```

### Batch Start/Complete

```bash
# Start work on multiple issues
track i start PROJ-1,PROJ-2,PROJ-3

# Complete multiple issues
track i done PROJ-1,PROJ-2 --state Done
```

### Batch Delete

```bash
# Delete multiple issues
track i del PROJ-1,PROJ-2,PROJ-3
```

### Batch Inspect

`track issue inspect` (alias `track i ix`) fetches full context for many issues
in one invocation with per-issue success/failure results — no shell loops
around `track issue get --full`. A failing issue is reported per-item instead
of aborting the run; pass `--strict` to exit non-zero (`6`, `partial_failure`)
after inspecting every item when any issue failed.

```bash
# Comma-separated IDs with opt-in context (default is fast: issue fields only)
track i ix PROJ-1,PROJ-2,PROJ-3 --include comments,links
track i ix PROJ-1,PROJ-2,PROJ-3 --include comments,links -o jsonl

# IDs from a file (one per line; "-" reads stdin), all context
track i ix --ids ids.txt --include all -o jsonl

# Select issues by query or template (same resolution as issue search)
track i ix --query "project: PROJ #Unresolved" --all --include comments -o jsonl
track i ix --template unresolved --project PROJ --limit 50 -o jsonl

# Stream IDs from stdin, one JSON object per line
track i ix --ids - --include comments -o jsonl < ids.txt
```

- In `-o text` (default), each inspected item renders as a compact detail block
  separated by `---`, ending with `# inspected N (S ok, F failed)` (and `# cut
  at TRACK_MAX_RESULTS=...` if capped).
- In `-o jsonl`, `inspect` streams one compact JSON object per item:
  - Success: `{"success": true, ...WorkItem fields..., "comments"?, "relations"?, "subtasks"?, "history"?, "warnings"?}`
  - Failure: `{"success": false, "key": "PROJ-404", "error": "...", "code": "not_found"}`
- Unsupported include capabilities or capped comment fetches become structured
  entries in that item's `warnings` array (`[{"include", "message"}]`); other
  include fetch failures are per-item errors.
- `--all` and `--include comments` honour the `TRACK_MAX_RESULTS` cap: when the
  item set is capped in `-o jsonl`, a `warning:` line goes to stderr so stdout
  remains pure JSONL. `issue get --full` reads the whole comment thread under
  the same cap (`comments.capped: true` in `-o jsonl` when cut).
- `subtasks` is a links-derived view: the subset of issue links whose type is a
  subtask/parent relationship (including types mapped via `[backend.link_mappings]`).
  Positional IDs and `--ids` can be combined; the merged list is deduplicated in
  input order.

### Declarative Apply Plans (`version: 3`)

Use `track apply <plan.json>` when a workflow needs several dependent operations in one backend-scoped run. Plans are JSON-only (`deny_unknown_fields`) and support `create_item`, `patch_item`, `transition_item`, `comment`, `link`, `unlink`, and guarded `delete_item` operations.

```bash
track apply plan.json --dry-run
track apply plan.json --validate --resume /tmp/track-apply-state.json
track -o jsonl apply plan.json
track apply delete-plan.json --allow-delete
```

Local refs from `create_item` are written as `$name` and resolve to the created or dedupe-reused work item `key` in later operations. `--resume` writes a `0600` JSON journal only to the explicit path you pass; it does not write hidden project state. Real `delete_item` operations require `--allow-delete`; dry-runs can inspect delete plans without it.

In JSONL mode, check `success` and the failed entry in `results` on stdout.
A stale write has `error_code` set to `conflict`. The process can still exit 6
if an earlier operation succeeded. Check `error` and any returned `key` before retrying.

For YouTrack, pass `--resume` on the **first** run. The journal saves the new issue key
before the CLI links a parent or requests an initial status. If either step fails, inspect
the failed operation's `key` and `error`. After resolving the blocker, rerun the same plan
with the same journal to finish the outstanding steps. If saving the journal itself failed,
use the returned key to finish manually. A fresh create can duplicate the issue.

```json
{
  "version": 3,
  "defaults": {"project": "PROJ", "validate": true},
  "operations": [
    {
      "ref": "parent",
      "op": "create_item",
      "title": "Parent item",
      "priority": "High",
      "attributes": {"Components": ["Core"]},
      "dedupe": {
        "query": {"project": "PROJ", "stages_not_in": ["done", "canceled"], "text": "Parent item"},
        "on_match": "reuse"
      }
    },
    {
      "op": "patch_item",
      "item": "$parent",
      "body": {"append": "\nUpdated by apply plan."},
      "attributes": {"Components": null}
    },
    {
      "op": "transition_item",
      "item": "$parent",
      "target": {"stage": "in_progress"}
    },
    {
      "op": "comment",
      "item": "$parent",
      "body": "Created from an apply plan."
    }
  ]
}
```

**Attribute values** in `attributes`: plain values (`"TLS"`, `3`, `true`, `["Core", "CLI"]`) coerced via the project schema; in `patch_item`, `null` clears an attribute and omitting leaves it unchanged. `body` accepts a string (replace) or `{"append": "..."}`.

### Batch Output Format

JSONL output (`-o jsonl`) emits a single-line structured summary:
```json
{
  "action": "updated",
  "succeeded": 2,
  "failed": 1,
  "items": [{"id": "10234", "key": "PROJ-1", "...": "..."}],
  "errors": [{"key": "PROJ-2", "code": "invalid_state", "error": "Invalid state..."}]
}
```

Every item is reported first; the command then exits `6` (`partial_failure`) if any item failed.

---

## Search Query Syntax

### YouTrack Query Examples

```bash
# Unresolved issues in project
track i s "project: PROJ #Unresolved" --limit 20

# By state
track i s "project: PROJ State: {In Progress}"

# By assignee
track i s "project: PROJ Assignee: me"

# Combined
track i s "project: PROJ #Unresolved Priority: Major"
```

### Jira JQL Examples

```bash
# Unresolved issues in project
track -b j i s "project = PROJ AND resolution IS EMPTY" --limit 20

# By status
track -b j i s "project = PROJ AND status = 'In Progress'"

# By assignee
track -b j i s "assignee = currentUser()"

# Combined
track -b j i s "project = PROJ AND resolution IS EMPTY AND priority = Major"
```

### GitHub Search Examples

```bash
# Open issues (repo is implicit from config)
track -b gh i s "is:open" --limit 20

# By label
track -b gh i s "is:open label:bug"

# By assignee
track -b gh i s "is:open assignee:username"

# Text search
track -b gh i s "is:open memory leak"

# Combined
track -b gh i s "is:open label:bug label:critical assignee:username"
```

### GitLab Filter Examples

```bash
# Open issues (project is implicit from config)
track -b gl i s "state=opened" --limit 20

# By label
track -b gl i s "labels=bug"

# By assignee (`@me` / `me` → scope=assigned_to_me; otherwise assignee_username[])
track -b gl i s "assignee_username=@me"
track -b gl i s "assignee_username=username"

# GitLab write-side assignees (`issue create`/`update`, `apply`):
#   @username or username   → resolved case-insensitively (project members, then /users)
#   numeric user id         → verified via GET /users/:id; unknown ids fail the operation
#   "" / "0" / "@0"         → clear assignees (empty assignee_ids array)
track -b gl i u 42 --assignee @username
track -b gl i u 42 --assignee 7
track -b gl i u 42 --assignee ""

# Recently updated
track -b gl i s "state=opened&order_by=updated_at&sort=desc"

# Text search
track -b gl i s "search=memory leak"

# Combined (multiple filters)
track -b gl i s "state=opened&labels=bug,critical"
```

### Linear Query Examples

```bash
track -b lin i s "project: ORE #Unresolved"
track -b lin i s "team: ORE state: {In Progress}"
track -b lin i s "project: ORE label: Bug assignee: me"
track -b lin i s "project: ORE priority: High"
```

### Query Syntax Comparison

| Concept | YouTrack | Jira JQL | GitHub Search | GitLab Filters | Linear |
|---------|----------|----------|---------------|----------------|--------|
| Project/team filter | `project: PROJ` | `project = PROJ` | implicit (owner/repo) | implicit (project_id) | `project: ORE` or `team: ORE` |
| Unresolved | `#Unresolved` | `resolution IS EMPTY` | `is:open` | `state=opened` | `#Unresolved` |
| Resolved | `#Resolved` | `resolution IS NOT EMPTY` | `is:closed` | `state=closed` | `#Resolved` |
| Open status | `State: Open` | `status = Open` | `is:open` | `state=opened` |
| In progress | `State: {In Progress}` | `status = "In Progress"` | `label:in-progress` | `labels=in-progress` |
| Current user | `Assignee: me` | `assignee = currentUser()` | `assignee:@me` | `assignee_username=@me` |
| Priority | `Priority: Major` | `priority = Major` | `label:priority-major` | `labels=priority::major` |
| Text search | `summary:~'keyword'` | `summary ~ "keyword"` | `keyword` (in query) | `search=keyword` |
| By label | `tag: {bug}` | `labels = bug` | `label:bug` | `labels=bug` |
| By component | — | `component = "Rendering"` | — | — |
| AND | implicit or `AND` | `AND` | space-separated | `&`-separated params |
| OR | `OR` | `OR` | N/A | N/A |

---

## Pagination

By default, search and list commands return up to 20 results. Use `--limit` / `--skip` for manual paging, or `--all` to fetch every result automatically.

### Flags

| Flag | Applies to | Behavior |
|------|-----------|----------|
| `--limit N` | `issue search`, `article list`, `article search` | Return at most N results (default: 20) |
| `--skip N` | Same as above | Skip the first N results |
| `--all` | `issue search`, `issue comments`, `article list`, `article search`, `article comments` | Fetch all pages automatically (conflicts with `--limit` / `--skip`) |

### Safety limit

`--all` caps results at **1000** by default to prevent accidental massive fetches. Override with the `TRACK_MAX_RESULTS` environment variable:

```bash
TRACK_MAX_RESULTS=5000 track i s "project: PROJ" --all
```

When `--all` (on `issue search`, `issue comments`, `article list`, `article search` or `article comments`) stops at the cap with more results left, `-o text` puts a `# ...` footer on stdout naming the cap instead of `complete`, while `-o jsonl` writes a `warning:` line to stderr so stdout stays pure JSONL. Comments have no query to narrow, so theirs say only to raise `TRACK_MAX_RESULTS`. For `issue inspect`, see Batch Inspect.

```
# 1000 shown, cut at TRACK_MAX_RESULTS=1000; more exist: narrow the query or raise TRACK_MAX_RESULTS
```

### Pagination footers

In `-o text` (default), search and list commands write a `# ...` footer on the last line of stdout with the total count (if known) and the next `--cursor` or `--skip` value:

```
# 20 shown of 847; more may exist: --skip 20, or --all for everything
```

In `-o jsonl`, `issue search` streams one compact `WorkItem` JSON object per line with zero non-JSON lines on stdout.

### Examples

```bash
# Fetch first 20 (default)
track i s "project: PROJ #Unresolved"

# Fetch next page
track i s "project: PROJ #Unresolved" --limit 20 --skip 20

# Fetch ALL unresolved issues
track i s "project: PROJ #Unresolved" --all

# Fetch all issues as JSONL (1 JSON object per line, for scripting)
track -o jsonl i s "project: PROJ #Unresolved" --all

# Fetch all articles in a project
track article list -p PROJ --all
```

---

## Common Workflows

### Get Issue Details

```bash
# YouTrack
track PROJ-123                    # Basic info (compact text)
track PROJ-123 --full             # With comments, links, subtasks
track -o jsonl PROJ-123           # 1-line JSONL for parsing

# Jira
track -b j PROJ-123
track -b j PROJ-123 --full
track -b j -o jsonl PROJ-123

# GitHub
track -b gh PROJ-42
track -b gh PROJ-42 --full
track -b gh -o jsonl PROJ-42

# GitLab
track -b gl PROJ-42
track -b gl PROJ-42 --full
track -b gl -o jsonl PROJ-42
```

### Create Issue

```bash
# YouTrack
track i new -p PROJ -s "Bug title" -d "Description" --priority "Major"
track i new -s "Subtask" --parent PROJ-100   # Subtask

# Jira
track -b j i new -p PROJ -s "Bug title" -d "Description"
track -b j i new -s "Subtask" --parent PROJ-100

# GitHub (project implicit from owner/repo config)
track -b gh i new -s "Bug title" -d "Description"
track -b gh i new -s "Subtask" --parent 10   # Sub-issue of #10

# GitLab (project implicit from project_id config)
track -b gl i new -s "Bug title" -d "Description"
track -b gl i new -s "Subtask" --parent 10   # Child of #10

# Description from file (avoids terminal escaping for complex content)
track i new -p PROJ -s "Bug title" --body-file description.md

# Description from stdin
cat spec.md | track i new -p PROJ -s "Feature" --body-file -
```

### Update Issue

```bash
# YouTrack
track i u PROJ-123 --summary "New title"
track i u PROJ-123 --field "Priority=Critical"
track i u PROJ-123 --field "Stage=Done"

# Jira
track -b j i u PROJ-123 --summary "New title"
track -b j i u PROJ-123 --description "Updated description"

# GitHub
track -b gh i u PROJ-42 --summary "New title"
track -b gh i u PROJ-42 --state closed        # Close issue (no delete)

# GitLab
track -b gl i u PROJ-42 --summary "New title"
track -b gl i u PROJ-42 --description "Updated description"
```

### State Transitions

```bash
# YouTrack - Quick commands
track i start PROJ-123       # Set to in-progress
track i complete PROJ-123    # Set to done

# YouTrack - Manual field update
track i u PROJ-123 --field "Stage=In Progress"

# Jira - Manual update (no quick commands)
track -b j i u PROJ-123 --field "status=In Progress"

# GitHub - Use state field (open/closed only)
track -b gh i u PROJ-42 --state closed

# GitLab - Use state field
track -b gl i u PROJ-42 --state close
```

### Comments

```bash
# Add comment (works with all backends)
track i cmt PROJ-123 -m "Started implementation"
track -b j i cmt PROJ-123 -m "Started implementation"
track -b gh i cmt PROJ-42 -m "Started implementation"
track -b gl i cmt PROJ-42 -m "Started implementation"

# Comment from file (avoids terminal escaping issues)
track i cmt PROJ-123 --body-file notes.md

# Comment from stdin
echo "Automated comment" | track i cmt PROJ-123 --body-file -

# List comments
track i comments PROJ-123
track -b j i comments PROJ-123
track -b gh i comments PROJ-42
track -b gl i comments PROJ-42
```

### Issue History

Retrieve the field-transition timeline (status/assignee/etc. changes) with
timestamps and authors — useful for flow metrics, cycle/lead time, and
per-issue lifecycle reporting. Supported on all backends.

```bash
track i history PROJ-123                       # Full timeline, newest first
track i history PROJ-123 --field status        # Only status transitions (canonical field)
track i history PROJ-123 --since 24h            # Window: s/m/h/d/w
track -o jsonl i history PROJ-123               # Streams 1 HistoryEvent JSON object per line
track -b gh i history 42                        # GitHub/GitLab use numeric ids
```

There is no batch form on `i history` directly: for multi-issue history, prefer
`track i ix PROJ-1,PROJ-2 --include history` (or `-o jsonl`).

`from`/`to` coverage differs by backend. Jira, YouTrack, and Linear carry the
prior value for every field. The event-based backends (GitHub timeline, GitLab
resource events) derive `from` only for the canonical `status` field; other
fields report `from: null` with the new value in `to`. (Linear label-change
history is a documented follow-up.)

### Link Issues

```bash
# YouTrack
track i link PROJ-1 PROJ-2               # Relates (default)
track i link PROJ-1 PROJ-2 -t blocked_by # PROJ-2 blocks PROJ-1
track i link PROJ-1 PROJ-2 -t subtask    # Subtask link

# Jira
track -b j i link PROJ-1 PROJ-2
track -b j i link PROJ-1 PROJ-2 -t blocks
track -b j i link PROJ-1 PROJ-2 -t subtask   # Set parent-child

# GitHub (subtask/parent only)
track -b gh i link 42 10 -t subtask      # Make #42 a sub-issue of #10
track -b gh i link 10 42 -t parent       # Make #10 parent of #42

# GitLab
track -b gl i link 42 10 -t subtask     # Make #42 a child of #10
track -b gl i link 10 42 -t parent      # Make #10 parent of #42
track -b gl i link 42 10                # relates_to (default)
```

Read links from the source to the target. `A blocks B` and `B blocked_by A`
describe the same edge. Prefer canonical names in commands and plans.
To migrate Track 2 scripts, preserve the source and target and translate
the old type according to the backend.

| Legacy name | YouTrack and Linear | Jira and GitLab |
| --- | --- | --- |
| `depends` | `blocked_by` | `blocks` |
| `required`, `required-for` | `blocks` | `blocked_by` |
| `relates` | `relates_to` | `relates_to` |
| `duplicate` | `duplicates` | `duplicates` |
| `duplicated-by` | `duplicated_by` | `duplicated_by` |

On all five trackers, `subtask` and `subtask-of` mean `child_of`, while `parent`
and `parent-of` mean `parent_of`. GitHub supports only these hierarchy kinds.

#### Custom Link Type Mappings

Map a canonical or custom name to a native type. A canonical key takes
precedence over its legacy alias. When both directions use the same native
type, configure both keys.

```toml
[jira.link_mappings]
blocks = "Requires"
blocked_by = "Requires"

[linear.link_mappings]
design-related = "similar"
```

Default mappings per backend:

| Canonical | YouTrack | Jira | GitLab | Linear |
|-----------|----------|------|--------|--------|
| `relates_to` | `Relates` | `Relates` | `relates_to` | `related` |
| `blocks` | `Depend` | `Blocks` | `blocks` | `blocks` |
| `blocked_by` | `Depend` | `Blocks` | `is_blocked_by` | `blocks` |
| `duplicates` | `Duplicate` | `Duplicate` | `relates_to` | `duplicate` |
| `duplicated_by` | `Duplicate` | `Duplicate` | `relates_to` | `duplicate` |

### Unlink Issues

```bash
# First, get the link ID from issue details:
track i g PROJ-123 --full        # Shows links with their IDs

# YouTrack (composite ID: bucket/target)
track i ul PROJ-123 "142-3t/PROJ-456"

# Jira (numeric link ID from issue links)
track -b j i ul PROJ-123 12345

# GitLab (numeric link ID)
track -b gl i ul 42 789
```

For a GitHub sub-issue, run `track -b gh issue get PARENT --full` and pass the child relation ID to `track -b gh issue unlink PARENT RELATION_ID`.

---

## Session Startup

```bash
# 1. Verify connection
track doctor --all-backends -o jsonl  # One command: per-backend capability audit
track config test                  # Quick single-probe alternative (YouTrack default)
track -b jira config test          # Jira
track -b gh config test            # GitHub
track -b gl config test            # GitLab

# 2. Get the project briefing (offline, a few hundred tokens)
track prime                        # States, required fields, enum values, users, templates
track prime -p PROJ                # Another cached project

# 3. Full aggregated context, when the briefing is not enough
track context                      # Full context from cache (compact text)
track context --refresh            # Force refresh from API
track context --include-issues     # Include unresolved issues
track -o jsonl context             # 1-line JSONL for parsing

# Alternative: Refresh cache separately
track cache refresh

# 4. View cached context (includes projects, fields, users, query templates)
track cache show                   # Compact text output
track -o jsonl cache show          # 1-line JSONL for parsing

# 5. Get unresolved issues (compact TSV text by default, or -o jsonl for 1 JSON object per line)
track -o jsonl i s "project: PROJ #Unresolved" --limit 20                          # YouTrack
track -b j -o jsonl i s "project = PROJ AND resolution IS EMPTY" --limit 20        # Jira
track -b gh -o jsonl i s "is:open" --limit 20                                      # GitHub
track -b gl -o jsonl i s "state=opened" --limit 20                                 # GitLab
```

**Tip**: Use `track prime` (compact text) or `track -o jsonl context` for a single-command context dump optimized for AI sessions.

### Cache Freshness

Check cache age and conditionally refresh:

```bash
# Check cache status (age, freshness, data counts)
track cache status
track -o jsonl cache status

# Conditional refresh - only if cache is older than duration
track cache refresh --if-stale 1h      # Refresh if older than 1 hour
track cache refresh --if-stale 30m     # Refresh if older than 30 minutes
track cache refresh --if-stale 1d      # Refresh if older than 1 day

# Force refresh (always)
track cache refresh
```

**Duration formats**: `1h` (hours), `30m` (minutes), `1d` (days), `60s` (seconds)

---

## AI-Optimized Features

### Prime Command

`track prime` prints the facts an agent most often gets wrong, from the local cache only:

```
# track · youtrack · https://yt.example.com · project DEMO (default) · you: jdoe · cache 2h old
state field: Stage = Backlog → Develop → Done*   (* = resolved)
required on create: Stage, Priority
fields:
  Priority (enum): Low, Normal, High, Critical
free-form fields: Assignee (user), Estimate (period)
users: jdoe, asmith
tags: backend, urgent
templates (-T): unresolved (42), bugs
commands:
  track DEMO-1 --full
  ...
```

- Lists are capped (`--max-values N`, default 12 per field; 15 users; 20 tags). A capped line
  ends with `… +N more (<command that lists them>)`.
- Lines starting with `!` are warnings: no cache yet, a cache written for another backend or
  another instance of it (its data is then not shown), or a cache older than a day.
- `track -o jsonl prime` gives the same facts on a single JSON line.
- `track prime --hook=<agent>` is for session-start hooks (`claude`, the default, `codex`,
  `cursor`, `antigravity`, `gemini`, `orek`). It prints that agent's hook JSON, always exits 0,
  and prints `{}` unless the session's folder has its own `.track.toml` (or `--config` is given).

### Context Command

Aggregates all relevant data for AI sessions in a single call:

```bash
track context                        # Full context (projects, fields, users, templates)
track context --project PROJ         # Filter to specific project
track context --refresh              # Force refresh from API
track context --include-issues       # Include unresolved issues
track context --issue-limit 25       # Limit included issues (default: 10)
track -o jsonl context               # 1-line JSONL output for parsing
```

**Output includes**: Backend info, projects, custom fields with enum values, tags/labels, link types, the selected workflow pack (if any), query templates (pack first, then unshadowed built-ins), assignable users, workflow hints (state transitions), issue counts per project/template, recent issues. Pack queries are marked as higher precedence; shadowed built-in counts are omitted.

### Template-Based Search

`-T` / `--template` matches a `[workflow_pack]` query first (case-insensitive), then cached built-ins. Prefer a pack in `.track.toml` for repo-specific views such as `ready` or `blocked`.

```bash
# Pack query (when [workflow_pack] defines ready)
track i s -T ready -p PROJ

# Built-in template with project
track i s --template unresolved --project PROJ
track i s -T my_issues -p PROJ

# Inspect the overlay without tracker credentials
track workflow list
track workflow show
track workflow validate

# Available built-in templates (see: track cache show / track workflow list)
# - unresolved: All unresolved issues
# - my_issues: Assigned to current user
# - recent: Recently updated (7 days)
# - high_priority: Critical/Major priority
# - in_progress: Currently in progress
# - bugs: Bug type issues
```

### Field Validation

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

```bash
track i new -p PROJ -s "Title" --field "Priority=Major"              # Checked, then created
track i new -p PROJ -s "Title" --field "Priority=Invalid" --dry-run  # Checked only
# Error: Invalid value 'Invalid' for field 'Priority'. Valid values: Critical, Major, Normal, Minor
track i u PROJ-123 --field "State=Done" --validate                   # Strict
track i u PROJ-123 --field "Custom=x" --no-validate                  # Sent as given
```

On YouTrack, `issue start` and `issue complete` use the project's primary state field.
Use `--state <NAME>` to choose a specific status. The shortcuts also accept `--field Stage`.
For a secondary state field, supply both its name and a value with `--field TestBugStatus --state Open`.
On create and update, `--field Priority=Major` and `--field Stage=Review` use the same
validation and workflow operations as `--priority Major` and `--status Review`.

A required YouTrack field with a server default can be omitted on create. Project workflows
can change that value or reject the next transition. If the issue was created and a follow-up
step failed, the CLI exits with code `6`. Check the returned key before taking any further action.
With `-o jsonl`, a direct create reports `error.key`, `error.step` and `retryable: false`
on stderr. Update the existing issue to finish the work.

### Post-Action Verification & Diffing

The CLI automatically verifies issue creation and update operations to detect "silent failures" where the backend ignores a requested field change (common with read-only fields or invalid state transitions).

- **Warnings**: If a requested field change is ignored, the CLI exits 0 but prints `warning:` to `stderr`. This helps AI agents realize that an update failed to apply.
- **Complete Diffing**: Use the `--verbose` (`-v`) flag on `create` or `update` commands to force an explicit "From -> To" diff of all fields. This diff detects:
  - Requested changes (e.g. `Summary: Old -> New`)
  - Server-side side effects (e.g. `(Side Effect) Stage: Open -> Done`)
  - Ignored requests (e.g. `CustomField (Ignored)`)

```bash
# Update with verbose diffing
track i u PROJ-123 --state "Done" --verbose

# Output looks like:
# --- Change Summary ---
#   State: In Progress -> Done
#   (Side Effect) Resolved: None -> 1711584000123
```

### Workflow Hints

The cache holds each project's state fields and their states, in workflow order, with the resolved ones marked. `track prime` prints them on one line; `track context` has them as JSONL.

```bash
track prime -p PROJ
# state field: Stage = Backlog → Develop → Review → Test → Done*   (* = resolved)
```

**JSONL schema fields** (from `track -o jsonl context`):
```json
{
  "workflow_hints": [{
    "project_short_name": "PROJ",
    "state_fields": [{
      "field_name": "Stage",
      "states": [
        {"name": "Backlog", "is_resolved": false, "ordinal": 1},
        {"name": "Develop", "is_resolved": false, "ordinal": 2},
        {"name": "Done", "is_resolved": true, "ordinal": 6}
      ]
    }]
  }]
}
```

Use the names exactly as listed. No tracker exposes its permitted transitions through this CLI: a transition the workflow refuses comes back as an error. (Before 2.0 the JSON also carried a `transitions` list. It was every pair of states, computed from the list above, and is gone.)

---

## Cache System

The cache stores comprehensive tracker context locally for fast lookups and AI context:

```bash
track cache refresh        # Fetch and store all cacheable data
track cache show           # Display cached data (compact text)
track -o jsonl cache show  # 1-line JSONL format (for programmatic use)
track cache path           # Show cache directory location
```

**Cache location**:
- **Project context** (`.track.toml` exists): `.tracker-cache/` in the current directory
- **Global context** (no `.track.toml`): `~/.tracker-cli/cache/`

**Project-scoped refresh**: When `default_project` is set, cache refresh only fetches detailed data (fields, users, workflows) for that project. Instance-level data (tags, link types, query templates) is always fetched in full.

**Cache directory** contains:

| Data | Description |
|------|-------------|
| **Backend metadata** | Backend type and base URL |
| **Default project** | From config, for context |
| **Projects** | IDs, short names, descriptions |
| **Custom fields** | Per project: name, type, required flag, **enum values** |
| **Tags/Labels** | Available tags (YouTrack/Jira) or labels (GitHub/GitLab) with IDs and colors |
| **Link types** | Issue link types (Relates, Blocks, Depends, etc.) |
| **Query templates** | Pre-built queries per backend (see below) |
| **Issue counts** | Per project, per template query (e.g., unresolved: 42, bugs: 7) |
| **Project users** | Assignable users per project |
| **Recent issues** | LRU cache of last 50 accessed issues |
| **Articles** | Knowledge base articles with hierarchy (YouTrack/Jira only) |

### Query Templates

The cache includes pre-built query templates for common searches. Use `track cache show` to see them:

| Template | YouTrack Query | Jira JQL |
|----------|---------------|----------|
| `unresolved` | `project: {PROJECT} #Unresolved` | `project = {PROJECT} AND resolution IS EMPTY` |
| `my_issues` | `project: {PROJECT} Assignee: me #Unresolved` | `project = {PROJECT} AND assignee = currentUser() AND resolution IS EMPTY` |
| `recent` | `project: {PROJECT} updated: -7d .. Today` | `project = {PROJECT} AND updated >= -7d` |
| `high_priority` | `project: {PROJECT} Priority: Critical,Major #Unresolved` | `project = {PROJECT} AND priority IN (Highest, High) AND resolution IS EMPTY` |
| `in_progress` | `project: {PROJECT} State: {In Progress}` | `project = {PROJECT} AND status = "In Progress"` |
| `bugs` | `project: {PROJECT} Type: Bug #Unresolved` | `project = {PROJECT} AND issuetype = Bug AND resolution IS EMPTY` |

Replace `{PROJECT}` with the actual project key (e.g., `PROJ`)

---

## Knowledge Base Notes

- **YouTrack**: Built-in Knowledge Base with readable IDs (`KB-A-1`)
- **Jira**: Uses Confluence at same domain (`/wiki` path auto-appended)
- **GitHub/GitLab**: No knowledge base support -- article commands return errors
- **Confluence IDs**: Numeric for both pages (`123456`) and spaces (`65957`)
- **Discover space IDs**: Run `track -b j a ls` to see existing pages with their space IDs
- **Content**: Supports `--content "text"` or `--body-file ./doc.md` (also accepts legacy `--content-file`)

---

## Output Formats

`track` v3.0 has strictly two output formats (`-o, --format <text|jsonl>`, or `TRACK_OUTPUT=text|jsonl`; an explicit `-o` always wins):

```bash
# Compact plain text (default, -o text / TRACK_OUTPUT=text)
track PROJ-123
track -o text PROJ-123

# Compact JSON Lines (-o jsonl / TRACK_OUTPUT=jsonl): 1 JSON object per line
track -o jsonl PROJ-123               # Single-object command: 1 compact JSON line
track --format jsonl p ls             # List command: 1 project JSON object per line
track -o jsonl i s "project: PROJ #Unresolved"

# Projected JSONL (--select)
track i s --stage in_progress -o jsonl --select key,title,status.stage,attributes.Components.value
```

**Use default compact text (`-o text`) for token-efficient reading, or `-o jsonl` (optionally with `--select`) when parsing JSON programmatically.**

`-o jsonl` works for every command except `completions`. List commands (`issue search`, `project list`, `tags list`, `issue comments`, `issue history`, `article list`, `article search`) and `issue inspect` stream one compact JSON object per line (and 0 lines when empty). Single-object commands (`issue get`, `project fields`, `context`, `prime`, `doctor`, `apply`, single writes, batch mutation summaries) emit a single compact JSON line. Nested arrays stay inside their line. In `-o jsonl`, stdout holds only JSONL; warnings and errors go to stderr.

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

### Compact text output (default, `-o text`)

`text` (`-o text` or `TRACK_OUTPUT=text`) is the default output format: compact plain text with zero ANSI colors, zero decoration, and explicit completeness footers.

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
| `article list` / `search` | TSV rows without body (`article get` prints full 2-space indented `body:`), then completeness footer |
| `context` | The `track prime` briefing (plus unresolved items TSV when `--include-issues`) |

It is typically a third to a fifth of the size of JSONL for the same data.

In `-o text`, search and list commands put a `# ...` completeness or pagination footer on the last
line of stdout (`complete`, how to fetch the next page with `--cursor` / `--skip`, or `cut at
TRACK_MAX_RESULTS=...`). In `-o jsonl`, stdout stays pure JSONL (one JSON object per line), and a
`warning:` line goes to stderr when `--all` hits `TRACK_MAX_RESULTS`.

`issue start` / `issue complete` JSONL reports:
`{"success": true, "id": "10234", "key": "PROJ-123", "action": "completed", "requested": {"stage": "done"}, "status": {"name": "Done", "stage": "done"}}`.

Subcommand help lists that command's own options. The global options (`-o`, `--select`, `-v`,
`-b`, `--config`, `--url`, `--token`, `--no-cache`, `--error-format`) are documented once, in
`track --help`, and accepted everywhere.

---

## Error Handling

> 3.0 builds on 2.0's exit codes and JSON-mode error envelopes; see "Upgrading to 3.0" in the README.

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
| 0 | Success (check stderr for post-write verification warnings) | |
| 1 | Any other failure | `api`, `parse`, `io`, `pagination_stalled`, `error` |
| 2 | The command line did not parse | (clap's own message) |
| 3 | Not found | `item_not_found`, `project_not_found`, `not_found`, `template_not_found`, `unknown_topic` |
| 4 | Not allowed or not set up | `auth`, `permission`, `not_configured`, `token_refused` |
| 5 | Refused as given: fix the command | `unknown_field`, `invalid_value`, `read_only_field`, `invalid_state`, `invalid_input`, `select_no_match`, `unsupported`, `conflict` |
| 6 | A batch partly failed or a YouTrack issue was created with an unfinished step | `partial_failure` |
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
| `select_no_match` | `--select` paths are not in this command's JSONL (a read; after a write it is a warning) |
| `not_configured`, `token_refused` | No usable config, or a repository config tried to redirect the token |
| `invalid_input`, `unsupported`, `conflict`, `api` | The tracker refused the request |
| `rate_limited`, `server`, `network` | Retryable: the tracker is limiting, failing or unreachable |
| `parse`, `pagination_stalled`, `io` | An unexpected response or a local file problem |
| `error` | Anything else |

Per-issue failures in batch results (`issue update A,B`, `issue inspect`) carry the same
`code` beside their `error` text.

Common errors and solutions:

| Error | Cause | Solution |
|-------|-------|----------|
| `Unauthorized` | Invalid/expired token | Check token, regenerate if needed |
| `Not found` | Issue/project doesn't exist | Verify ID, check project access |
| `Project not found` | Invalid project key | The error lists available projects; or use `track p ls` |
| `Connection refused` | Wrong URL or network issue | Verify URL, check network |
| `Rate limited` | Too many API requests (GitHub) | Wait and retry; check `x-ratelimit-reset` header |
| `<Backend> URL/token not configured` | No config file, or the setting is missing | Run `track init`, or pass `--url`/`--token` (or set `TRACKER_URL`/`TRACKER_TOKEN`) |
| `owner not configured` | GitHub missing owner | `track config set github.owner <OWNER>` |
| `repo not configured` | GitHub missing repo | `track config set github.repo <REPO>` |
| `No project ID configured` | GitLab missing project_id | `track config set gitlab.project_id <ID>` |

---

## Quick Reference Card

```bash
# === SETUP & CONTEXT ===
track config test                  # Test connection
track doctor --all-backends        # Audit backend capabilities (ok/degraded/failed/skipped)
track cache refresh                # Refresh cache (recommended first step)
track cache show                   # View cached context (projects, fields, users, query templates, issue counts)

# === BACKEND CONFIGURATION ===
track config backend youtrack      # Set default to YouTrack
track config backend jira          # Set default to Jira
track config backend github        # Set default to GitHub
track config backend gitlab        # Set default to GitLab
track config backend linear        # Set default to Linear
track config show                  # Show current config (including backend)
track config keys                  # List all config keys

# === YOUTRACK (when default or with -b yt) ===
track PROJ-123                     # Get issue (compact text)
track -o jsonl PROJ-123            # Get as 1-line JSONL
track i s "project: PROJ #Unresolved" --limit 20  # or --all
track i new -p PROJ -s "Summary" --priority "Normal"
track i u PROJ-123 --field "Stage=Done"
track i cmt PROJ-123 -m "Comment"
track i link PROJ-1 PROJ-2 -t blocked_by
track i ul PROJ-1 "142-3t/PROJ-2" # Remove a link (use ID from --full)
track p ls                         # List projects

# === CUSTOM FIELD ADMIN (YouTrack only) ===
track field list                   # List field definitions
track field new "Priority" -t enum -p PROJ --values "Low,Medium,High"
track bundle list -t enum          # List bundles
track bundle create "Status" -t state --values "Open,Done" --resolved "Done"

# === JIRA (when default or with -b j) ===
track -b j PROJ-123                # Get issue (or just 'track PROJ-123' if default is jira)
track -b j -o jsonl PROJ-123       # Get as 1-line JSONL
track -b j i s "project = PROJ AND resolution IS EMPTY" --limit 20
track -b j i new -p PROJ -s "Summary"
track -b j i u PROJ-123 --summary "New title"
track -b j i cmt PROJ-123 -m "Comment"
track -b j i link PROJ-1 PROJ-2
track -b j p ls                    # List projects

# === GITHUB (when default or with -b gh) ===
track -b gh PROJ-42                # Get issue by number
track -b gh -o jsonl PROJ-42       # Get as 1-line JSONL
track -b gh i s "is:open" --limit 20
track -b gh i new -s "Summary"     # Create issue (project from config)
track -b gh i u PROJ-42 --summary "New title"
track -b gh i u PROJ-42 --state closed  # Close issue
track -b gh i cmt PROJ-42 -m "Comment"
track -b gh p ls                   # List repos

# === GITLAB (when default or with -b gl) ===
track -b gl PROJ-42                # Get issue by IID
track -b gl -o jsonl PROJ-42       # Get as 1-line JSONL
track -b gl i s "state=opened" --limit 20
track -b gl i new -s "Summary"     # Create issue (project from config)
track -b gl i u PROJ-42 --summary "New title"
track -b gl i del PROJ-42          # Delete issue
track -b gl i cmt PROJ-42 -m "Comment"
track -b gl i link PROJ-1 PROJ-2   # Link issues
track -b gl p ls                   # List projects

# === LINEAR (when default or with -b lin) ===
track -b lin ORE-123               # Get issue by Linear identifier
track -b lin -o jsonl ORE-123      # Get as 1-line JSONL
track -b lin i s "project: ORE #Unresolved" --limit 20
track -b lin i new -p ORE -s "Summary" --field "Project=Track CLI"
track -b lin i u ORE-123 --state Done
track -b lin i cmt ORE-123 -m "Comment"
track -b lin i link ORE-1 ORE-2 -t blocked_by
track -b lin p ls                  # List Linear teams
```

---

## Example .track.toml Configurations

### Multi-Backend Setup

```toml
# Default backend
backend = "youtrack"
default_project = "PROJ"

# YouTrack settings
[youtrack]
url = "https://youtrack.example.com"
token = "perm:xxx"

# Jira settings (use with -b jira)
[jira]
url = "https://company.atlassian.net"
email = "user@company.com"
token = "api-token"

# GitHub settings (use with -b github)
[github]
token = "ghp_xxxxxxxxxxxx"
owner = "myorg"
repo = "myrepo"

# GitLab settings (use with -b gitlab)
[gitlab]
token = "glpat-xxxxxxxxxxxx"
url = "https://gitlab.com/api/v4"
project_id = "12345"

# Linear settings (use with -b linear)
[linear]
token = "lin_api_xxxxxxxxxxxx"
url = "https://linear.app/myworkspace"
default_team = "ORE"
default_linear_project = "Track CLI"
```

### GitHub-Only Setup

```toml
backend = "github"

[github]
token = "ghp_xxxxxxxxxxxx"
owner = "myorg"
repo = "myrepo"
```

### GitLab-Only Setup

```toml
backend = "gitlab"

[gitlab]
token = "glpat-xxxxxxxxxxxx"
url = "https://gitlab.com/api/v4"
project_id = "12345"
namespace = "mygroup"
```

### Linear-Only Setup

```toml
backend = "linear"
default_project = "ORE"

[linear]
token = "lin_api_xxxxxxxxxxxx"
url = "https://linear.app/myworkspace"
default_linear_project = "Track CLI"
```

---

## Important Notes

1. **Persistent backend**: `track config backend github` sets default permanently
2. **Backend override**: `-b github`/`-b gh`, `-b gitlab`/`-b gl`, or `-b linear`/`-b lin` overrides per-command
3. **Output formats**: Default `-o text` emits compact uncolored plain text; pass `-o jsonl` (optionally with `--select`) for 1-JSON-object-per-line output
4. **Issue shortcut**: `track PROJ-123` = `track issue get PROJ-123`
5. **Default project**: `track config project PROJ` to skip `-p` flag
6. **Field discovery**: `track p f PROJ` or `track cache show` lists custom fields with valid values
7. **Cache context**: `track cache refresh` fetches projects, fields, users, link types, query templates, issue counts, and articles
8. **Query templates**: `[workflow_pack]` in `.track.toml` overlays cached built-ins; `track workflow list` shows the effective set. Cache still holds built-in queries — check `track cache show`
9. **Jira limitations**: No project creation, no custom field admin
10. **GitHub limitations**: No issue delete (close instead), no general issue links (only subtask/parent; use `#N` references for others), no knowledge base
11. **GitLab limitations**: No project creation, no knowledge base
12. **Linear limitations**: No team creation, no knowledge base; native Linear Project is a field/association, not the CLI project
13. **Query syntax**: YouTrack `project: PROJ` vs Jira `project = PROJ` vs GitHub `is:open` vs GitLab `state=opened` vs Linear `project: ORE #Unresolved`
14. **Confluence IDs**: Numeric page IDs (`123456`) and space IDs (`65957`), not project keys
15. **Custom field admin**: YouTrack only - use `track field new` for convenience command that creates field with values and attaches to project
16. **GitHub issue IDs**: Use numeric IDs (e.g., `42`), not project-prefixed keys
17. **GitLab IIDs**: Project-scoped issue numbers; the client strips `#` prefix automatically
18. **Pagination**: Use `--all` to fetch all results; `--limit`/`--skip` for manual paging. Safety cap at 1000 results (override with `TRACK_MAX_RESULTS`)
19. **Issue counts**: `track context` and `track cache show` include per-project issue counts for each query template
20. **`--body-file`**: All commands accepting text body input (`-d`, `-m`, `--content`) also accept `--body-file <path>` to read from a file, or `--body-file -` to read from stdin. Useful for complex content with special characters, code blocks, or markdown that would be difficult to pass as CLI arguments
