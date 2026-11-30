---
title: Query Syntax
description: Search query syntax for issues and articles on each backend.
---

Each backend uses its native query language for `track issue search`. Article
search and listing use backend-native filters where supported (see pagination
below).

## YouTrack

```bash
track i s "project: PROJ #Unresolved"
track i s "project: PROJ State: {In Progress}"
track i s "project: PROJ Assignee: me Priority: Major"
```

## Jira (JQL)

```bash
track -b jira i s "project = PROJ AND resolution IS EMPTY"
track -b jira i s "project = PROJ AND status = 'In Progress'"
track -b jira i s "assignee = currentUser() AND priority = Major"
```

## GitHub

```bash
track -b github i s "is:open label:bug"
track -b github i s "is:closed assignee:username"
track -b github i s "is:issue is:open"
```

GitHub uses GitHub's search query syntax (not traditional issue queries).

## GitLab

```bash
track -b gitlab i s "state=opened&search=bug fix"
track -b gitlab i s "labels=priority::high&search=performance"
```

GitLab uses project-scoped search with filter parameters.

## Linear

```bash
track -b linear i s "project: ORE #Unresolved"
track -b linear i s "team: ORE state: {In Progress}"
track -b linear i s "project: ORE label: Bug assignee: me"
```

Linear exposes teams as `track` projects. The `Project` field on issues maps to
Linear's native project association (`--field "Project=Track CLI"`).

## Transparent pagination

`issue search`, `issue comments`, `article list`, `article search`, and
`article comments` support an `--all` flag that fetches every page
automatically:

```bash
track i s "project: PROJ #Unresolved" --all      # All unresolved issues
track -o json i s "project: PROJ" --all           # As JSON for scripting
track article list -p PROJ --all                  # All articles in a project
```

The default safety cap is **1000 results**; override it with the
`TRACK_MAX_RESULTS` environment variable. `--all` conflicts with `--limit` and
`--skip`.

When `--all` stops at the cap with more results left, it says so instead of
presenting the list as complete: a hint on stderr in text, JSON and JSONL
output, and the last line of `-o agent` output:

```
  ┄┄ 1000 results shown (--all stopped at the 1000-result cap)  ·  more exist: narrow the query or raise TRACK_MAX_RESULTS
# 1000 shown, cut at TRACK_MAX_RESULTS=1000; more exist: narrow the query or raise TRACK_MAX_RESULTS
```

(Comments have no query to narrow, so theirs say only to raise
`TRACK_MAX_RESULTS`.) `issue inspect --all` caps the issue set and each issue's
comments the same way: a capped issue set adds `capped_at` to the JSON report
(plus the stderr hint) and a note to the text report, and an issue whose
comments were cut gets a `comments` entry in its `warnings`. `issue get --full`
reads the whole comment thread under the same cap; when the cap cut it, the
JSON envelope adds `comments_capped_at` (with the stderr hint) and the text and
agent views stop calling the comments they show the newest. A result of
exactly the cap is still reported complete.
