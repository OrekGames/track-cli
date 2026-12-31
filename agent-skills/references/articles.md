# Knowledge base articles & wiki documents

Read when working with documents: YouTrack Knowledge Base, Confluence (Jira), or GitHub/GitLab Wiki.

## Operations

| Operation | YouTrack | Jira / Confluence |
|-----------|----------|-------------------|
| Get | `track a g KB-A-1` | `track -b j a g 123456` |
| List | `track a ls --project PROJ` | `track -b j a ls --project 65957` |
| Search | `track a s "query"` | `track -b j a s "query"` |
| Create | `track a new -p PROJ --title "Title" --body "# Content"` | `track -b j a new -p 65957 --title "Title" --body "# Content"` |
| Update | `track a u KB-A-1 --title "New" --append-body "\nMore"` | `track -b j a u 123456 --title "New" --append-body "\nMore"` |
| Delete | `track a del KB-A-1` | `track -b j a del 123456` |
| Tree / Move | `track a tree KB-A-1` / `track a move KB-A-1 --parent KB-A-2` | same (where hierarchy is supported) |
| Comments | `track a comments KB-A-1 [--limit 10\|--all]` | `track -b j a comments 123456` |
| Add comment | `track a cmt KB-A-1 -m "Text"` | `track -b j a cmt 123456 -m "Text"` |

Aliases: `article`, `wiki`, `doc`, `a`. Body flags: `--body` (aliases `--content`, `-c`), `--append-body` (lossless append on update — preferred when `body_lossy` is `true`, e.g. Confluence XHTML), `--body-file <PATH>` (`-` for stdin). Title alias: `--summary`/`-s`. Label flag: `--label` (alias `--tag`/`-t`).

List and search support `--limit`, `--skip`, `--cursor`, and `--all`.

## Backend Capabilities

- **YouTrack**: Full KB support (hierarchy, move, comments, attachments).
- **Jira**: Optional Confluence integration configured under `[jira.confluence]` (`url`, `email`, `token`, `disabled`). Uses numeric page/space IDs.
- **GitHub / GitLab**: Backed by the repository git wiki (uses system `git` CLI; no `article comments`).
- **Linear**: No knowledge base (`knowledge_base: false`); commands fail with `unsupported` (exit `5`).
