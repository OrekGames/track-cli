# YouTrack

Read when the project uses YouTrack (the default backend).

| Aspect | Value |
|--------|-------|
| **Flag** | `-b youtrack` / `-b yt` (default) |
| **Auth** | Bearer token |
| **Native Query** | `project: PROJ #Unresolved` |
| **Item Keys** | `PROJ-123` |
| **Knowledge Base** | Yes (`article` commands, hierarchy, comments, attachments) |
| **Schema / Field Admin** | Yes (`project new`, `field`, `bundle`) |
| **Delete / Links / Unlink** | Yes / Yes (`blocks`, `parent_of`, `relates_to`, `duplicates`, custom) / Yes |
| **FilterCaps** | All except `milestone` and `ready_dag` |

## Setup

```toml
backend = "youtrack"
url = "https://youtrack.example.com"
token = "perm:xxx"
default_project = "PROJ"
```

```bash
track init --url https://youtrack.example.com --token YOUR_TOKEN --project PROJ
```

Env vars: `YOUTRACK_URL`, `YOUTRACK_TOKEN`.

## Queries

```bash
track i s --stage todo,in_progress --priority high
track i s "project: PROJ #Unresolved" --limit 20
track i s "project: PROJ State: {In Progress}"
track i s "project: PROJ Assignee: me"
```

## Notes

- Validation is strict (`exhaustive_fields: true`): unknown attributes or out-of-bundle values fail before the write.
- Status field name varies by project (`State` or `Stage`); `track prime` prints the exact name.
- Custom field and bundle DDL (`track field`, `track bundle`, `track project new/attach-field`) exists only on YouTrack.
