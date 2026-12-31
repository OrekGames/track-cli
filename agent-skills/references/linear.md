# Linear

Read when the project uses Linear (`-b linear` / `-b lin`).

| Aspect | Value |
|--------|-------|
| **Flag** | `-b linear` / `-b lin` |
| **Auth** | Personal API key |
| **Native Query** | `project: ORE #Unresolved` |
| **Item Keys** | `ORE-123` |
| **Knowledge Base** | No (`knowledge_base: false`) |
| **Item Attachments / Schema Admin** | No / No |
| **Delete / Links / Unlink** | Yes / Yes (`blocks`, `relates_to`, `duplicates`, `parent_of`) / Yes |
| **FilterCaps** | All except `kinds` and `ready_dag` |

## Setup

```toml
backend = "linear"
default_project = "ORE" # Linear team key/name/id

[linear]
token = "lin_api_xxxxxxxxxxxx"
url = "https://linear.app/your-workspace" # used by track open
# api_url = "https://api.linear.app/graphql"
# default_linear_project = "Track CLI"
```

```bash
track init --url https://linear.app/your-workspace --token lin_api_TOKEN --backend linear --project ORE
```

Env vars: `LINEAR_TOKEN`, `LINEAR_API_URL`, `LINEAR_URL`, `LINEAR_DEFAULT_TEAM`, `LINEAR_DEFAULT_PROJECT`.

## Queries

```bash
track -b lin i s --stage in_progress --priority high --assignee me
track -b lin i s "project: ORE #Unresolved"
track -b lin i s "team: ORE state: {In Progress}"
track -b lin i s "project: ORE label: Bug assignee: me"
```

## Notes

- Linear teams map to `track` projects (`ORE-123`).
- Native Linear Project maps via `--field "Project=Track CLI"` or `linear.default_linear_project`.
- Unknown labels on create/update are rejected; inspect valid labels/states via `track -o jsonl p f ORE` or `track prime`.
- Settable attributes: `Project` (plus core flags `--status`/`--stage`, `--priority`, `--assignee`, `--label`, `--milestone`, `--parent`).
