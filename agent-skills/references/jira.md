# Jira

Read when the project uses Jira (`-b jira` / `-b j`), or Confluence for articles.

| Aspect | Value |
|--------|-------|
| **Flag** | `-b jira` / `-b j` |
| **Auth** | Basic Auth (email + API token) |
| **Native Query** | JQL: `project = PROJ AND statusCategory != Done` |
| **Item Keys** | `PROJ-123` |
| **Knowledge Base** | Optional Confluence (`[jira.confluence]`) |
| **Label Write / Schema Admin** | No / No |
| **Delete / Links / Unlink** | Yes / Yes / Yes |
| **FilterCaps** | All except `ready_dag` |

## Setup

```toml
backend = "jira"
url = "https://your-domain.atlassian.net"
email = "you@example.com"
token = "your-api-token"

[jira.confluence]
url = "https://your-domain.atlassian.net/wiki" # optional
# disabled = false
```

```bash
track init --url https://company.atlassian.net --token API_TOKEN --backend jira --email you@example.com
```

Env vars: `JIRA_URL`, `JIRA_EMAIL`, `JIRA_TOKEN`, `JIRA_CONFLUENCE_URL`, `JIRA_CONFLUENCE_EMAIL`, `JIRA_CONFLUENCE_TOKEN`, `JIRA_CONFLUENCE_DISABLED`.

## Queries

```bash
track -b j i s --stage todo,in_progress --priority high
track -b j i s "project = PROJ AND statusCategory != Done ORDER BY created DESC" --limit 20
track -b j i s "project = PROJ AND status = 'In Progress'"
track -b j i s "assignee = currentUser()"
```

Native query strings are passed to Jira as JQL verbatim. Prefer `statusCategory != Done` (or `--stage`) over `resolution IS EMPTY`, which still matches Done issues whose workflow never sets Resolution.

## Notes

- Jira Cloud search is cursor-based with no total count; prefer `--cursor` or `--all` over deep `--skip`.
- When `body_lossy` is `true` (ADF projected to Markdown), prefer `--append-body` on `i u` or `{"append": "..."}` in `track apply` to preserve rich formatting.
- On `i u`, transitions run **before** field patches so an invalid transition fails before any field mutation.
- Check `status.stage` (`done`/`canceled`) for closedness — `resolved_at` may be `null` on finished issues.
- `Priority`, `Type`, and `Components` values are validated from the instance schema; unknown attributes emit warnings rather than hard errors.
- Confluence uses numeric page/space IDs.
