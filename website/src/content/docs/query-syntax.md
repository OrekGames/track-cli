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
track -o json i s "project: PROJ" --all           # As JSON for scripting
track article list -p PROJ --all                  # All wiki pages in a project
```

For these four commands, `--all` stops at a safety cap of **1000 results** by
default; raise it with the `TRACK_MAX_RESULTS` environment variable. track does
not say when it stops at the cap, so raise the cap if you might have more
results than that. `--all` conflicts with `--limit` and `--skip`.

`article comments` also takes `--all`. There it shows every comment the service
returns for one request, instead of only the first `--limit` comments; it does
not fetch further pages.
