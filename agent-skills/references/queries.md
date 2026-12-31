# Queries, structured filters, and `-T` templates

Read when searching across backends, filtering portably, or configuring `[workflow_pack]` templates.

## Two Query Modes

1. **Structured Filter (`FilterSpec`) — portable across backends**:
   Pass CLI filter flags directly to `track i s` (or a structured JSON object in `apply` `dedupe.query` / `[[workflow_pack.queries]]`):
   ```bash
   track i s --stage triage,todo,in_progress
   track i s --stage in_progress --priority urgent,high --assignee me
   track i s --project PROJ --kind Bug --label networking --milestone v3.0 --text "timeout"
   track i s --status "In Progress" --assignee unassigned
   ```
   Flags: `--stage`, `--status` (alias `--state`), `--priority` (`urgent|high|normal|low|none`), `--kind`, `--assignee` (`me|unassigned|<handle>`), `--label` (alias `--tag`, repeatable, ALL must match), `--milestone`, `--text`, `--project` (`-p`).
   Each backend declares `FilterCaps` (visible in `track doctor -o jsonl`). Requesting an unsupported predicate (for example `is_ready` on SaaS trackers or `--milestone` on YouTrack) fails fast with `unsupported_filter` (exit `5`).

2. **Native Query — passed verbatim**:
   Pass a positional query string to `track i s "<query>"`. Each backend executes it in its native syntax.

## Native Syntax Comparison

| Concept | YouTrack | Jira JQL | GitHub Search | GitLab Filters | Linear |
|---------|----------|----------|---------------|----------------|--------|
| Project | `project: PROJ` | `project = PROJ` | implicit (`owner/repo`) | implicit (`project_id`) | `project: ORE` |
| Unresolved | `#Unresolved` | `statusCategory != Done` | `is:open` | `state=opened` | `project: ORE #Unresolved` |
| Resolved | `#Resolved` | `statusCategory = Done` | `is:closed` | `state=closed` | — |
| Status | `State: {In Progress}` | `status = "In Progress"` | `label:in-progress` | `labels=in-progress` | `state: {In Progress}` |
| Current user | `Assignee: me` | `assignee = currentUser()` | `assignee:@me` | `assignee_username=@me` | `assignee: me` |
| Priority | `Priority: Major` | `priority = Major` | `label:priority-major` | `labels=priority::major` | `priority: High` |
| Text search | `summary: keyword` | `summary ~ "keyword"` | `keyword` | `search=keyword` | `keyword` |

## `-T` Query Templates & Precedence

`track i s -T <name>` resolves templates in strict precedence order:
1. **Repo/user `[workflow_pack]`** (selected whole from `--config`, else `./.track.toml`, else `~/.tracker-cli/.track.toml`).
2. **Cached server templates** (`ProjectSchema.server_templates` in `snapshot.json`).
3. **Universal portable `FilterSpec` built-ins** (always available offline — no backend-specific query syntax required):
   - `unresolved`: `stages_not_in: ["done", "canceled"]`
   - `in_progress`: `stages_in: ["in_progress"]`
   - `my_issues`: `assignee: "me", stages_not_in: ["done", "canceled"]`
   - `high_priority`: `priorities_in: ["urgent", "high"], stages_not_in: ["done", "canceled"]`
   - `bugs`: `kinds_in: ["Bug"], stages_not_in: ["done", "canceled"]`
   - `recent`: `updated_since: now - 7d, sort: "updated_desc"`

Run `track workflow list` with the selected backend to see its defaults.
GitHub and GitLab add `no_assignee` and sort `recent` without a date cutoff.
GitHub includes closed issues in `recent` and adds `enhancements`. GitLab
limits `recent` to open issues and uses the `priority::high` label for
`high_priority`. A search that needs an unsupported filter fails explicitly.

```bash
track workflow list             # Effective pack + server templates + built-ins (offline)
track workflow show             # Selected pack, source, and queries
track workflow validate         # Offline validation (shadows_builtin is a warning)
track i s -T unresolved -p PROJ
track i s -T ready -p PROJ
```

### `[workflow_pack]` Format

Queries accept either a **native string** (`query = "..."` or `raw = "..."`) or a **structured `FilterSpec` table**:

```toml
[workflow_pack]
name = "Team Backlog"
default_project = "PROJ"

[[workflow_pack.queries]]
name = "ready"
description = "Items ready for implementation."
query = { stages_in = ["todo"], labels_all = ["ready"] }

[[workflow_pack.queries]]
name = "yt_custom"
description = "Native YouTrack query."
query = "project: {PROJECT} #Unresolved State: {Ready}"
```

Query names must be lowercase snake_case (`^[a-z][a-z0-9_]*$`) and unique case-insensitively. Semantic errors fail `workflow` and `-T` commands instead of silently falling back to built-ins. Pack queries are never written into `.tracker-cache/`.
