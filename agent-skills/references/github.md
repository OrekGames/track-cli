# GitHub

Read when the project uses GitHub Issues (`-b github` / `-b gh`).

| Aspect | Value |
|--------|-------|
| **Flag** | `-b github` / `-b gh` |
| **Auth** | Bearer token (PAT) |
| **Native Query** | `is:open label:bug` |
| **Item Keys** | Numeric `42` (or `owner/repo#42`) |
| **Knowledge Base** | Yes via git repo wiki (requires `git` on `PATH`; no article comments) |
| **Issue Delete / Unlink** | No (close instead) / No |
| **Links** | `parent_of` (sub-issues) only |
| **Schema Admin / Item Attachments** | No / No |

## Setup

```toml
backend = "github"

[github]
token = "ghp_xxxxxxxxxxxx"
owner = "your-org"
repo = "your-repo"
# api_url = "https://api.github.com"  # default, omit unless GHE
```

```bash
track init --url https://api.github.com --token ghp_TOKEN --backend github --project your-org/your-repo
```

Env vars: `GITHUB_TOKEN`, `GITHUB_OWNER`, `GITHUB_REPO`, `GITHUB_API_URL`.

## Queries

```bash
track -b gh i s --stage todo --label bug --assignee me
track -b gh i s "is:open" --limit 20
track -b gh i s "is:open label:bug assignee:@me"
track -b gh i s "is:open memory leak"
```

## Notes

- Use numeric keys (`42`) or `owner/repo#42`, never project-prefixed keys like `PROJ-42`.
- Bare-ID shortcut (`track PROJ-123`) does not match numeric IDs; use `track -b gh i g 42`.
- `issue create` requires `-p owner/repo` or `default_project`.
- Use `--status`, `--stage`, `--assignee`, `--label` (alias `--tag`), and `--milestone` — not `--field`.
- Status/stage values map `open` (`todo`), `closed` (`done`), and `not_planned` / `canceled` (`closed` with `state_reason: "not_planned"`), accepting common aliases (`done`/`resolved`/`completed`, `not planned`/`cancelled`/`wontfix`, `in progress`/`reopened`).
- GitHub wiki sync invokes the system `git` binary with scoped header auth (`GIT_CONFIG_COUNT`) and never embeds tokens in URLs or `.git/config`.
