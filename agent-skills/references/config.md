# Configuration, doctor and setup

Read when a command fails for configuration reasons, or to set up or audit a backend.

## Configuration

**Preferred**: Use `.track.toml` (created by `track init` or manually). Avoid passing `--url`/`--token` as CLI flags except for one-off calls.

### Config File (`.track.toml`)

Place in your project directory (or `~/.tracker-cli/.track.toml` for global defaults):

**YouTrack**:
```toml
backend = "youtrack"
url = "https://youtrack.example.com"
token = "perm:xxx"
default_project = "PROJ"
```

**Jira (+ optional Confluence)**:
```toml
backend = "jira"
url = "https://your-domain.atlassian.net"
email = "you@example.com"
token = "your-api-token"

[jira.confluence]
url = "https://your-domain.atlassian.net/wiki" # optional; defaults to Jira host /wiki
# email = "you@example.com"                    # optional; defaults to jira.email
# token = "your-confluence-token"              # optional; defaults to jira.token
# disabled = false
```

**GitHub**:
```toml
backend = "github"

[github]
token = "ghp_xxxxxxxxxxxx"
owner = "your-org"
repo = "your-repo"
# api_url = "https://api.github.com"  # default, omit unless GHE
```

**GitLab**:
```toml
backend = "gitlab"

[gitlab]
token = "glpat-xxxxxxxxxxxx"
url = "https://gitlab.com/api/v4"
project_id = "12345"
# namespace = "your-group"
```

**Linear**:
```toml
backend = "linear"
default_project = "ORE" # Linear team key/name/id

[linear]
token = "lin_api_xxxxxxxxxxxx"
url = "https://linear.app/your-workspace" # used by track open
# api_url = "https://api.linear.app/graphql"
# default_linear_project = "Track CLI"
```

### Quick Setup (`track init`)

```bash
track init --url https://youtrack.example.com --token YOUR_TOKEN --project PROJ
track init --url https://company.atlassian.net --token API_TOKEN --backend jira --email you@example.com
track init --url https://api.github.com --token ghp_TOKEN --backend github --project your-org/your-repo
track init --url https://gitlab.com/api/v4 --token glpat-TOKEN --backend gitlab --project 12345
track init --url https://linear.app/your-workspace --token lin_api_TOKEN --backend linear --project ORE
```

Pass `-g`/`--global` to write `~/.tracker-cli/.track.toml`. GitHub and GitLab require `--project`.

### Install Agent Skills & Hooks

```bash
track agent install    # Skills, session-start hooks, and instructions for supported tools
track agent status     # Show installed skills/hooks/instructions
track agent uninstall  # Remove what `agent install` wrote
track init --skills    # Skills only
```

| Agent | User Skill Path |
|-------|-----------------|
| Orek.ai | Orek's user config folder, `skills/track/` |
| Claude Code | `~/.claude/skills/track/` |
| Codex, Cursor, Gemini CLI | `~/.agents/skills/track/` |
| Antigravity | `~/.gemini/config/skills/track/` |
| GitHub Copilot | `~/.copilot/skills/track/` |

### Environment Variables

| Backend | Variables |
|---------|-----------|
| Any backend | `TRACKER_BACKEND`, `TRACKER_URL`, `TRACKER_TOKEN`, `TRACKER_CONFIG`, `TRACKER_<KEY>`, `TRACK_OUTPUT`, `TRACK_ERROR_FORMAT`, `TRACK_NO_CACHE`, `TRACK_CACHE_DIR`, `TRACK_SCHEMA_TTL`, `TRACK_MAX_RESULTS` |
| YouTrack | `YOUTRACK_URL`, `YOUTRACK_TOKEN` |
| Jira | `JIRA_URL`, `JIRA_EMAIL`, `JIRA_TOKEN`, `JIRA_CONFLUENCE_URL`, `JIRA_CONFLUENCE_EMAIL`, `JIRA_CONFLUENCE_TOKEN`, `JIRA_CONFLUENCE_DISABLED` |
| GitHub | `GITHUB_TOKEN`, `GITHUB_OWNER`, `GITHUB_REPO`, `GITHUB_API_URL` |
| GitLab | `GITLAB_TOKEN`, `GITLAB_URL`, `GITLAB_PROJECT_ID`, `GITLAB_NAMESPACE` |
| Linear | `LINEAR_TOKEN`, `LINEAR_API_URL`, `LINEAR_URL`, `LINEAR_DEFAULT_TEAM`, `LINEAR_DEFAULT_PROJECT` |

**Precedence** (highest wins): CLI flags → env vars → local `.track.toml` → global `~/.tracker-cli/.track.toml`.

**Repository token guard**: If a repo's `.track.toml` sets a backend URL (or `github.api_url` / `linear.api_url`) without its own token, `track` refuses with `token_refused` (exit `4`) rather than forwarding a global/env token to that host. Never run `track config trust` yourself; ask the user or pass `--config ~/.tracker-cli/.track.toml`.

### Config Management

```bash
track config show               # Show config with origin markers
track config test               # Single connectivity probe (online)
track config keys               # List all settable keys
track config backend github     # Switch default backend
track config project PROJ       # Set default project
track config set <key> <value>  # Set a value (-g writes global config)
track config get <key>          # Read a value (secrets print redacted)
track config clear [-g]         # Delete config file
track config path               # Show config file paths
track config trust              # User decision only
track config untrust            # Revoke trust
```

`link_mappings` tables and `[workflow_pack]` are config-file-only. Set `system_certs = true` (or `SSL_CERT_FILE`) when behind a corporate TLS inspection proxy.

### Doctor (Capability Audit)

```bash
track doctor -o jsonl
track doctor --all-backends -o jsonl
track -b gitlab doctor -o jsonl
track doctor --project PROJ --write-check
track doctor --all-backends --strict
```

`track doctor` combines static **`capabilities`** (`filter`, `deletable_items`, `relation_kinds`, `unlink`, `knowledge_base`, `knowledge_hierarchy`, `knowledge_comments`, `history`, `item_attachments`, `comment_attachments`, `atomic_batch`, `label_write`, `schema_ddl`, `optimistic_locking`) with live non-mutating probes. Unsupported ports immediately report `skipped` without firing failing HTTP requests.

JSONL shape (1 compact line):
`{"summary": {"backends_checked", "ok", "degraded", "failed"}, "backends": [{"backend", "status", "capabilities": {...}, "checks": [{"name", "status", "message?", "sample_count?"}], "recommendation?"}]}`.
