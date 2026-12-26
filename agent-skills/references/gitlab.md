# GitLab

Read when the project uses GitLab Issues (`-b gitlab` / `-b gl`).

| Aspect | Value |
|--------|-------|
| **Flag** | `-b gitlab` / `-b gl` |
| **Auth** | Private token |
| **Native Query** | `state=opened&labels=bug` |
| **Item Keys** | Numeric `42` (or `#42`) |
| **Knowledge Base** | Yes via git wiki (no article comments) |
| **Delete / Links / Unlink** | Yes / Yes (`blocks`, `relates_to`, `duplicates`, `parent_of`) / Yes |
| **Schema Admin** | No |

## Setup

```toml
backend = "gitlab"

[gitlab]
token = "glpat-xxxxxxxxxxxx"
url = "https://gitlab.com/api/v4"
project_id = "12345"
# namespace = "your-group"
```

```bash
track init --url https://gitlab.com/api/v4 --token glpat-TOKEN --backend gitlab --project 12345
```

Env vars: `GITLAB_TOKEN`, `GITLAB_URL`, `GITLAB_PROJECT_ID`, `GITLAB_NAMESPACE`.

## Queries

```bash
track -b gl i s --stage todo --label bug --assignee me
track -b gl i s "state=opened&labels=bug,critical" --limit 20
track -b gl i s "state=opened&assignee_username=@me"
track -b gl i s "state=opened&order_by=updated_at&sort=desc"
track -b gl i s "search=memory leak"
```

Native query keys honored by `GET /projects/:id/issues`: `state`, `labels`, `search`, `assignee_username`, `order_by`, `sort`. `assignee_username=@me` or `me` maps to `scope=assigned_to_me`.

## Write-Side Assignees

`--assignee` accepts:
- `@username` or `username` (resolved case-insensitively)
- numeric user ID (verified via `GET /users/:id`)
- `""`, `"0"`, or `"@0"` to clear assignees

```bash
track -b gl i new -p 12345 --title "Title" --assignee @username
track -b gl i u 42 --assignee ""
```

## Notes

- Use numeric keys (`42`) or `#42`; use `track -b gl i g 42` instead of the bare-ID shortcut.
- `issue create` requires `-p` or `default_project`.
- Use `--status`, `--stage`, `--assignee`, `--label` (alias `--tag`), and `--milestone` — not `--field`.
- Status values are `Open` (`todo`, `reopen`) and `Closed` (`done`, `close`); `canceled` stage also closes the issue.
