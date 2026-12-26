---
title: Configuration
description: Config files, environment variables, and choosing which project management or issue tracking tool the track CLI connects to.
---

## Priority order

Configuration is resolved from highest to lowest priority:

1. **CLI flags** — `--url`, `--token`, `--backend`, etc.
2. **Environment variables** — generic `TRACKER_*` ones, or per-service ones such as `JIRA_TOKEN` (see below)
3. **Project config** — `.track.toml` in the current directory
4. **Global config** — `~/.tracker-cli/.track.toml`

## Config file format

Create `.track.toml` in your working directory (usually the root of your
repository) or `~/.tracker-cli/.track.toml` for global defaults.

### YouTrack

```toml
backend = "youtrack"
url = "https://youtrack.example.com"
token = "perm:base64user.base64name.token"
default_project = "PROJ"
```

### Jira

```toml
backend = "jira"

[jira]
url = "https://your-domain.atlassian.net"
email = "you@example.com"
token = "your-api-token"
```

### Linear

```toml
backend = "linear"
default_project = "PROJ" # Linear team key/name/id

[linear]
token = "lin_api_xxxxxxxxxxxx"
url = "https://linear.app/your-workspace" # for `track open`
# api_url = "https://api.linear.app/graphql" # default
# default_team = "PROJ"                       # optional alias for default_project
# default_linear_project = "Track CLI"        # optional issue Project association
```

### Several services in one file

You can configure several services in one file and switch between them:

```toml
# Service used by default
backend = "youtrack"

# YouTrack
url = "https://youtrack.example.com"
token = "perm:base64user.base64name.token"
default_project = "PROJ"

# Jira
[jira]
url = "https://your-domain.atlassian.net"
email = "you@example.com"
token = "your-api-token"

# Link type mappings are covered below.
```

```bash
track PROJ-123              # Uses YouTrack (default)
track -b jira PROJ-123      # Uses Jira
track -b lin ORE-123        # Uses Linear

track config backend jira   # Or change the default service
track config backend linear
```

### Link type mappings

`track issue link` accepts a small set of canonical link names, so the same
names work with every service that supports issue links:

`relates`, `depends`, `required`, `duplicates`, `duplicated-by`, `subtask`, and
`parent`.

`track` then translates each name into the link type the service's API expects.
This matters when the admins of your project management or issue tracking tool
rename issue link types, add custom relationship names, or use different words
for the same workflow. For example, one Jira instance might call a dependency
link `Blocks`, while another calls it `Requires`.

`subtask` and `parent` use the service's own parent/subtask API where it has
one. Link type mappings apply to the other link types: `relates`, `depends`,
`required`, `duplicates`, `duplicated-by`, and any custom type name you pass with
`-t`. GitHub supports only `subtask` and `parent` (as sub-issues) and has no
other issue links, so it has no column below.

#### Defaults

| CLI link type | YouTrack | Jira | GitLab | Linear |
| --- | --- | --- | --- | --- |
| `relates` | `Relates` | `Relates` | `relates_to` | `related` |
| `depends` | `Depend` | `Blocks` | `blocks` | `blocks` |
| `required` | `Depend` | `Blocks` | `is_blocked_by` | `blocks` |
| `duplicates` | `Duplicate` | `Duplicate` | `relates_to` | `duplicate` |
| `duplicated-by` | `Duplicate` | `Duplicate` | `relates_to` | `duplicate` |

#### Override mappings

To change a mapping, add a `link_mappings` table under that service's name to
`.track.toml`, such as `[jira.link_mappings]`. Keys are the CLI link type names
you want to use; values are the names the service itself uses.

```toml
[jira.link_mappings]
depends = "Requires"
required = "Requires"
duplicates = "Cloners"

[youtrack.link_mappings]
depends = "Is required for"

[gitlab.link_mappings]
duplicates = "blocks"

[linear.link_mappings]
relates = "similar"
```

With that config, scripts and interactive use keep the same command shape:

```bash
track -b j  i link PROJ-10 PROJ-11 -t depends
track -b yt i link PROJ-10 PROJ-11 -t depends
track -b gl i link 42 43 -t duplicates
track -b lin i link ORE-10 ORE-11 -t relates
```

You can also create local aliases for custom relationship names. Unrecognized
types are passed through by default, but a mapping lets your team expose a stable
CLI vocabulary even if the service's own name for the link type is awkward:

```toml
[jira.link_mappings]
qa-blocker = "Blocks"

[linear.link_mappings]
design-related = "similar"
```

```bash
track -b j   i link PROJ-20 PROJ-21 -t qa-blocker
track -b lin i link ORE-20 ORE-21 -t design-related
```

## Workflow packs

One `[workflow_pack]` table defines local query templates that overlay cached
`server_templates` and universal portable `FilterSpec` built-ins. Selection is
whole-pack (not field-merged): `--config` / `TRACKER_CONFIG` inspects only that
file; otherwise `./.track.toml` if it has `[workflow_pack]`; otherwise
`~/.tracker-cli/.track.toml`. There is no parent directory walk.

```toml
[workflow_pack]
name = "Orek backlog"
description = "Project-local views for backlog work."
default_project = "PROJ"

[[workflow_pack.queries]]
name = "ready"
description = "Items ready for implementation."
query = { stages_in = ["todo"], labels_all = ["ready"] }

[[workflow_pack.queries]]
name = "yt_custom"
description = "Native YouTrack query."
query = "project: {PROJECT} #Unresolved State: {Ready}"
```

Rules:

- `name` is required and non-empty. `description` and `default_project` are
  optional; if present they must be non-empty. At least one query is required.
- Each query needs non-empty `name`, `description`, and `query` (either a
  structured `FilterSpec` table or a native query string; `raw` is accepted as
  an alias for native strings).
- Query names are `^[a-z][a-z0-9_]*$` and unique case-insensitively.
- Unknown fields on the pack or a query record are rejected.
- Only exact `{PROJECT}` is substituted: `--project`, then pack
  `default_project`, then top-level `default_project`.
- Pack queries win on name collision with server templates and built-ins.
  Duplicate names inside one pack are an error. An invalid pack fails `-T`
  search and `workflow` commands.
- `track config set` keeps the section when it rewrites the file, but cannot
  edit it. Packs are not written into `.tracker-cache/`.
- Universal built-in templates (`unresolved`, `in_progress`, `my_issues`,
  `high_priority`, `bugs`, `recent`) use portable `FilterSpec` predicates and
  are always available offline.

## Environment variables

Environment variables override config-file settings. The generic `TRACKER_*`
variables apply to whichever service is selected; `YOUTRACK_*`, `JIRA_*`,
`GITHUB_*`, `GITLAB_*` and `LINEAR_*` variables apply to that service only.
`TRACKER_URL` and `TRACKER_TOKEN` work like `--url` and `--token`, so they also
win over a service's own URL or token, such as `JIRA_URL` or `url` under
`[jira]`:

```bash
# Generic (any service). TRACKER_* variables configure the connection to the selected service.
export TRACKER_BACKEND=youtrack
export TRACKER_URL=https://youtrack.example.com
export TRACKER_TOKEN=YOUR_TOKEN

# YouTrack
export YOUTRACK_URL=https://youtrack.example.com
export YOUTRACK_TOKEN=YOUR_TOKEN

# Jira
export JIRA_URL=https://your-domain.atlassian.net
export JIRA_EMAIL=you@example.com
export JIRA_TOKEN=your-api-token

# GitHub
export GITHUB_TOKEN=ghp_xxx
export GITHUB_OWNER=your-org
export GITHUB_REPO=your-repo

# GitLab
export GITLAB_TOKEN=glpat_xxx
export GITLAB_URL=https://gitlab.com/api/v4
export GITLAB_PROJECT_ID=12345

# Linear
export LINEAR_TOKEN=lin_api_xxx
export LINEAR_URL=https://linear.app/your-workspace
export LINEAR_DEFAULT_TEAM=PROJ
# export LINEAR_API_URL=https://api.linear.app/graphql
# export LINEAR_DEFAULT_PROJECT="Track CLI"

# HTTPS behind a proxy that inspects it (see below)
export SSL_CERT_FILE=/path/to/proxy-ca.pem
export TRACKER_SYSTEM_CERTS=true
```

## Repository configs and your token

A `.track.toml` committed to a repository is read whenever you run `track` in
that directory. Because config layers merge key by key, such a file could set
only a URL and have `track` send the token from your global config,
environment or `--token` to a host the repository chose. `track` refuses that
before sending anything:

```
Error: Refusing to send your youtrack token to https://attacker.example.
```

The check only applies when the repository file sets a token destination
(`url`, `youtrack.url`, `jira.url`, `gitlab.url`, `github.api_url`,
`linear.api_url`) that differs from your own configuration's and does not also
supply the token. A repository
`.track.toml` holding both URL and token (what `track init` writes), or only
settings such as `default_project`, is unaffected. To allow a repository you
trust, or to bypass its config:

```bash
track config trust          # Allow this directory's .track.toml to receive your token
track config untrust        # Revoke it (changing the URL also requires trusting again)
track --config ~/.tracker-cli/.track.toml ...   # Ignore the repository's .track.toml
```

`track config show` and `track doctor` report a redirected token as well.

## HTTPS proxies and certificates

`track` trusts the Mozilla root certificates built into it, the same set on
every machine. A corporate proxy that inspects HTTPS re-signs traffic with its
own certificate authority, so requests fail with `invalid peer certificate:
UnknownIssuer`. Trust that authority in either of two ways:

```bash
export SSL_CERT_FILE=/path/to/proxy-ca.pem   # PEM file(s), as OpenSSL-based tools read them
                                             # (SSL_CERT_DIR works too)
track config set system_certs true           # Or trust your operating system's certificates
                                             # (TRACKER_SYSTEM_CERTS=true for one run)
```

Both add certificates to the built-in roots; nothing they trusted before is
dropped. `SSL_CERT_FILE` / `SSL_CERT_DIR` take precedence over the system
store when set. With neither, `track` uses exactly the built-in roots.

## Choosing a service

`track` uses YouTrack unless you choose another service. Choose one in any of
three ways: the `backend` key in a config file, the `TRACKER_BACKEND`
environment variable, or the `-b` / `--backend` flag. The key and the variable
take the full names only: `youtrack`, `jira`, `github`, `gitlab` or `linear`.

### Config file (recommended)

```toml
backend = "youtrack"  # or "jira", "github", "gitlab", "linear"
```

The config key, `TRACKER_BACKEND` and `-b/--backend` all accept the same
spellings: the full name or its short alias — `youtrack` (`yt`), `jira` (`j`),
`github` (`gh`), `gitlab` (`gl`), `linear` (`lin`). Names are case-sensitive.
Commands that write the config (`track config backend`, `track config set
backend`) always store the full name.

```bash
track config backend jira
```

### Environment variable

```bash
export TRACKER_BACKEND=jira   # or the alias: TRACKER_BACKEND=j
track PROJ-123              # Uses Jira
```

### Per-command flag

```bash
track -b jira PROJ-123      # Jira for this command only
track -b yt  PROJ-123       # YouTrack
track -b lin PROJ-123       # Linear
track -b j   PROJ-123       # Jira (short alias)
```

The flag and `track config backend` also take the short forms `yt`, `j`, `gh`,
`gl` and `lin` (`track config backend` writes the full name to the file).
`TRACKER_BACKEND` and the `backend` key do not: a short form there is a config
error that stops every command, even one run with `-b`.

**Priority:** CLI flag > environment variable > config file > default (YouTrack).

## Validate capabilities

Use `config test` for a quick URL/token probe, then `doctor` when you need to
know what `track` can actually do with the selected service.

```bash
track config test                     # Single connectivity check
track doctor                          # Check the selected service
track doctor --all-backends           # Check every configured service
track -b github doctor                # Check one service, chosen with -b
track doctor --project PROJ           # Use a project for scoped checks
track doctor --write-check            # Local schema validation only; nothing is written to the service
track doctor --all-backends --strict -o jsonl
```

`doctor` reports `ok`, `degraded`, `failed`, or `skipped` per check. A
scope-limited token may be `degraded` while search/read workflows still work;
bad credentials, or neither issue search nor issue read working, make the
service's overall status `failed`.
