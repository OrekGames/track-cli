---
title: Query Syntax
description: How to write issue search queries for YouTrack, Jira, GitHub, GitLab, and Linear with track.
---

`track issue search` takes the query style each service uses: YouTrack
queries, Jira JQL, GitHub search qualifiers, and GitLab filter parameters.
Linear has no text query language, so track reads a YouTrack-style query and
turns it into Linear's filters. Wiki page search and listing
(`track wiki search`, `track wiki list`; also `track article`) use each
service's own filters where it has them (see pagination below); track has no
wiki support for Linear.
The examples below use `-b` (short for `--backend`) to choose the service; leave
it off to use your default.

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

GitHub queries use GitHub's issue search qualifiers, such as `is:open` and
`label:bug`. track limits the search to the configured repository.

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

`track` treats each Linear team as a project. Linear's own projects are set
through the `Project` field on issues (`--field "Project=Track CLI"`).

## Transparent pagination

`issue search`, `issue comments`, `article list`, and `article search` support
an `--all` flag that fetches page after page of results for you:

```bash
track i s "project: PROJ #Unresolved" --all      # All unresolved issues
track -o jsonl i s "project: PROJ" --all         # As JSON Lines for scripting
track article list -p PROJ --all                  # All wiki pages in a project
```

For these four commands, `--all` stops at a safety cap of **1000 results** by
default; raise it with the `TRACK_MAX_RESULTS` environment variable. `--all`
conflicts with `--limit` and `--skip`.

When `--all` stops at the cap with more results left, track says so instead of
presenting the list as complete: a `# ...` footer on the last line of `-o text`
output, or a `warning:` line on stderr in `-o jsonl` output (keeping stdout
pure JSONL):

```
# 1000 shown, cut at TRACK_MAX_RESULTS=1000; more exist: narrow the query or raise TRACK_MAX_RESULTS
```

A result of exactly the cap is still reported complete.

`article comments` also takes `--all`. There it shows every comment on the
wiki page instead of only the first `--limit` comments, under the same cap. Comments
have no query to narrow, so their hint says only to raise `TRACK_MAX_RESULTS`.

`issue inspect --all` caps the issue set and each issue's comments the same
way: a capped issue set adds a `# cut at TRACK_MAX_RESULTS=...` footer in
`-o text` (or a `warning:` line on stderr in `-o jsonl`), and an issue whose
comments were cut gets a `comments` entry in its `warnings`. `issue get --full`
reads the whole comment thread under the same cap; when the cap cuts it, the
JSONL envelope marks `comments.capped: true` (with the stderr warning) and
`-o text` appends the `# ... cut at TRACK_MAX_RESULTS=...` footer.
