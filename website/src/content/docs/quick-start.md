---
title: Quick Start
description: Connect track to your project management or issue tracking tool and run your first commands.
---

## 1. Initialize configuration

Create a `.track.toml` in your working directory, usually the root of your
repository (or `~/.tracker-cli/.track.toml` for a global config used
everywhere):

A local `.track.toml` can contain API tokens. Unless you pass `--global`,
`track init` adds `.track.toml` and `.tracker-cache/` (track's local cache
directory) to the `.gitignore` in the same directory, if there is one. If there
is no `.gitignore` yet, add those entries before committing.

```bash
# YouTrack (the default when --backend is omitted)
track init --url https://youtrack.example.com --token YOUR_TOKEN

# Jira
track init --url https://your-domain.atlassian.net --token YOUR_TOKEN \
  --backend jira --email you@example.com

# GitHub (--project is owner/repo)
track init --url https://api.github.com --token YOUR_GITHUB_TOKEN \
  --backend github --project your-org/your-repo

# GitLab (--project is the project ID or path)
track init --url https://gitlab.com/api/v4 --token YOUR_GITLAB_TOKEN \
  --backend gitlab --project your-group/your-project

# Linear (URL is the workspace URL used by `track open`)
track init --url https://linear.app/your-workspace --token YOUR_LINEAR_API_KEY \
  --backend linear --project PROJ
```

`--backend` chooses which service to connect to: `youtrack`, `jira`, `github`,
`gitlab`, or `linear`.

## 2. Install editor skills (optional, recommended for AI-assisted workflows)

`track init --skills` installs the bundled `track` skill reference so AI
coding assistants (Orek.ai, Claude Code, Codex, Cursor, Antigravity, Gemini CLI,
Copilot) know the command aliases, JSON output mode, cache/context
workflow, differences between the supported services, and safe batch
patterns.

```bash
track init --skills           # Install skills only; connection settings are left unchanged
track init --skills --url ... # Combine with configuration initialization
```

Supported agent destinations:

| Agent | Installed path |
| --- | --- |
| Orek.ai | Orek's user config folder, `skills/track/` |
| Claude Code | `~/.claude/skills/track/` |
| Codex, Cursor, Gemini CLI | `~/.agents/skills/track/` |
| Antigravity | `~/.gemini/config/skills/track/` |
| GitHub Copilot | `~/.copilot/skills/track/` |

Each holds `SKILL.md` plus `references/`. Orek's user config folder is `$OREK_HOME/config/`,
else `~/Library/Application Support/orek-ai/` (macOS), `~/.config/orek-ai/` (Linux) or
`%APPDATA%\orek-ai\config\` (Windows).

The skill files do not store credentials. They are documentation for
assistants; `.track.toml` remains the config file that holds your API tokens
and connection settings.

## 3. Set a default project (optional)

```bash
track config project PROJ
```

## 4. Test the connection

```bash
track config test    # Quick URL/token check
track doctor         # Deeper capability audit
```

`config test` makes one simple request (it lists projects) to check that your
URL and token work. `doctor` checks the practical capabilities you will rely on:
search, issue reads, comments, links, field schema, field admin, wiki pages (the
`articles` check), and optional local write validation.

## 5. Basic usage

```bash
track PROJ-123              # Get an issue (shortcut for `issue get`)
track PROJ-123 --full       # With comments, links, and subtasks
track open PROJ-123         # Open in browser

track i s --stage todo,in_progress             # Portable structured search
track i s "project: PROJ #Unresolved"          # Native query (YouTrack syntax)
track i new -p PROJ --title "New item"         # Create (-s/--summary alias also works)
track i u PROJ-123 --priority High             # Update

track wiki list -p PROJ                        # List wiki pages in a project
```

Output defaults to token-efficient compact plain text (`-o text` or `TRACK_OUTPUT=text`: uncolored TSV lists, lowercase `fields:`/`meta:` details, 1-line receipts, and explicit completeness footers). Pass `-o jsonl` (or set `TRACK_OUTPUT=jsonl`) for compact JSON Lines (one JSON object per line, trimmable with `--select`):

```bash
track PROJ-123                # Compact plain text (default, -o text)
track -o jsonl PROJ-123       # Compact JSON Lines (1 JSON object per line)
```

Search queries use each service's own syntax; see
[Query Syntax](/track-cli/query-syntax/) for Jira, GitHub, and GitLab.

Next: see [Configuration](/track-cli/configuration/) for the full set of options,
or the [Commands](/track-cli/commands/) reference.
