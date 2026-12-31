# Projects, labels, fields, links and aliases

Read for project and label management, YouTrack field/bundle administration, link type mappings, and the full alias table.

## Project Operations

| Operation | Command |
|-----------|---------|
| List | `track p ls` (add `-b gh`/`-b gl` for other backends) |
| Get | `track p g PROJ` |
| Schema & States | `track -o jsonl p f PROJ` (full `ProjectSchema`: states, stages, priorities, kinds, fields, values) |
| Create | `track p new -n "Name" --key "KEY" [-l "leader"]` (YouTrack only; alias `-s` for `--short-name`) |
| Attach field | `track p attach-field PROJ -f <FIELD_ID> --bundle <BUNDLE_ID> [--required]` (YouTrack only) |

## Label / Tag Management

Available on YouTrack, GitHub, GitLab, and Linear (read-only on Jira — `label_write` is `false`):

```bash
track t ls [-p PROJ]                                            # List labels/tags
track t create "regression" --tag-color "#d73a4a" -d "desc"     # Create (alias: --label-color)
track t update "regression" --new-name "reg" --tag-color d73a4a
track t rm "regression"
```

**Note**: label color flag is `--tag-color` (alias `--label-color`).

## Custom Field & Bundle Admin (YouTrack Only)

| Operation | Command |
|-----------|---------|
| List fields | `track field ls` |
| Create field | `track field create "Name" -t enum` |
| Create + attach | `track field new "Name" -t enum -p PROJ --values "Val1,Val2,Val3"` |
| List bundles | `track bundle ls -t enum` |
| Create bundle | `track bundle create "Name" -t enum --values "Val1,Val2"` |
| Add value | `track bundle add-value <BUNDLE_ID> -t enum --value "NewValue"` |

**Careful**: values flags are `--values` (`field new`, `bundle create`) and `--value` (`bundle add-value`); `-v` is the global `--verbose` flag. `field new` requires both `--project` and `--values`. `bundle add-value` invalidates cached schemas in `snapshot.json`.

**Field types**: `enum`, `multi-enum`, `state`, `text`, `date`, `integer`, `float`, `period`

```bash
track field new "Status" -t state -p PROJ --values "Open,In Progress,Done" --resolved "Done"
track bundle create "Bug Status" -t state --values "Open,Fixed,Closed" --resolved "Fixed,Closed"
```

## Relation / Link Types

Use `blocks` when the source blocks the target and `blocked_by` for the
reverse direction. On YouTrack and Linear, `depends` means `blocked_by`
and `required` or `required-for` means `blocks`. Jira and GitLab reverse
these legacy meanings. Use `relates_to` (`relates`, `related`), `duplicates`
(`duplicate`) or `duplicated_by` (`duplicated-by`) for other links.

Use `parent_of` (`parent`, `parent-of`) or `child_of` (`child`, `subtask`,
`subtask-of`) for hierarchy. GitHub supports only these sub-issue links.

Set native type names under `link_mappings` in `.track.toml`. Canonical keys
take precedence over legacy keys. If your Jira administrator renamed the
Blocks type to Requires, map both directions to that native name.

```toml
[jira.link_mappings]
blocks = "Requires"
blocked_by = "Requires"
```

To find a `relation_id` for `unlink`, check `relations[].id` in
`track -o jsonl PROJ-1 --full`.

## Command Aliases

| Full | Aliases |
|------|---------|
| `track issue` | `track i` |
| `track issue get` | `track i g` |
| `track issue create` | `track i new`, `track i c` |
| `track issue update` | `track i u` |
| `track issue search` | `track i s`, `track i find` |
| `track issue inspect` | `track i ix` |
| `track issue delete` | `track i rm`, `track i del` |
| `track issue comment` | `track i cmt` |
| `track issue history` | `track i hist` |
| `track issue complete` | `track i done`, `track i resolve` |
| `track issue unlink` | `track i ul` |
| `track project` | `track p` |
| `track project list` | `track p ls` |
| `track project get` | `track p g` |
| `track project fields` | `track p f` |
| `track tags` | `track t`, `track labels` |
| `track tags list` | `track t ls` |
| `track config` | `track cfg` |
| `track article` | `track a`, `track wiki`, `track doc` |
| `track context` | `track ctx` |
| `track field list` | `track field ls` |
| `track bundle list` | `track bundle ls` |

## Other Commands

```bash
track open PROJ-123        # Open in browser (no key = dashboard); -o jsonl returns {"success":bool,"url":...}
track completions zsh      # Shell completions (bash|zsh|fish|powershell|elvish); offline
track guide <topic>        # Print embedded reference topic (offline)
```
