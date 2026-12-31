---
title: Overview
description: track wraps the APIs of YouTrack, Jira (with Confluence), GitHub, GitLab, and Linear behind one command-line interface for issues and projects, plus wiki pages on every service except Linear.
---

`track` is a command-line interface for project management and issue tracking
tools, built in Rust. It wraps the APIs of **YouTrack**, **Jira** (with
Confluence), **GitHub**, **GitLab**, and **Linear** behind one set of commands,
so you get, create, search, and update issues (and wiki pages, on every service
except Linear) with the same command names whichever of these tools your team
uses. What a command can do still depends on the service;
[Supported Services](/track-cli/backends/) lists the differences.

## Why track

- **Five services, one command set** — YouTrack, Jira (with Confluence),
  GitHub, GitLab, and Linear.
- **Issue Management** — get, create, update, delete, and search issues
  (GitHub issues can be closed but not deleted).
- **Batch Operations** — inspect, update, delete, or complete many issues at
  once, or run a plan file of changes with `track apply`.
- **Transparent Pagination** — the `--all` flag fetches page after page for
  you, up to 1000 results by default (`TRACK_MAX_RESULTS` raises the cap).
- **Custom Fields** — set priority, state, assignee, and any field with
  validation.
- **Comments & Links** — comment on issues and link them together (on GitHub,
  only subtask links).
- **Wiki and docs** — manage wiki pages with `track wiki` (also
  `track article`): YouTrack Knowledge Base, Confluence (through your Jira
  connection), and GitHub and GitLab wikis.
- **Capability Audit** — `track doctor` reports what each service you have
  configured can actually do before you rely on it.
- **Rich context & workflows** — context aggregation, query templates, and
  workflow hints for humans and AI automation.
- **Output Formats** — token-efficient compact plain text by default (`-o text`,
  with TSV lists, lowercase `fields:`/`meta:` details, and 1-line receipts) and
  compact JSON Lines (`-o jsonl`, one JSON object per line); `--select` keeps
  only the JSONL fields you need.
- **Flexible Config** — CLI flags, environment variables, or a config file.

## Next steps

- [Installation](/track-cli/installation/) — install with the native installer,
  Homebrew, Cargo, or a prebuilt binary.
- [Quick Start](/track-cli/quick-start/) — connect track to your project
  management or issue tracking tool and run your first commands.
- [Configuration](/track-cli/configuration/) — config files, environment
  variables, and choosing which service track connects to.
- [Commands](/track-cli/commands/) — full command reference and aliases.
