---
title: Supported Services
description: "How track works with each supported project management and issue tracking tool (YouTrack, Jira (with Confluence), GitHub, GitLab, and Linear): what works, how to configure it, and example commands."
---

`track` wraps the APIs of five project management and issue tracking tools
behind one set of commands: YouTrack, Jira (with Confluence), GitHub, GitLab,
and Linear. The command names stay the same, but each service has its own
authentication, identifier rules, search syntax, and limits. Use this page to
see what `track` can do with the service you use (chosen with `-b`/`--backend`
or the `backend` key in your config file) and which of that service's quirks
matter before you automate a workflow.

## At a glance

<div class="backend-card-grid">
  <article class="backend-card">
    <h3>YouTrack</h3>
    <p>Full automation for issues, fields, tags, links, and Knowledge Base pages.</p>
    <p class="backend-card-meta">IDs: <code>PROJ-123</code>, articles like <code>KB-A-1</code></p>
  </article>
  <article class="backend-card">
    <h3>Jira (with Confluence)</h3>
    <p>Best for Jira Cloud teams that also want Markdown-authored documentation published into Confluence pages.</p>
    <p class="backend-card-meta">IDs: issue keys, numeric Confluence page/space IDs</p>
  </article>
  <article class="backend-card">
    <h3>GitHub</h3>
    <p>Best for repository-scoped issue workflows, labels, milestones, comments, sub-issues, and Markdown wiki pages.</p>
    <p class="backend-card-meta">IDs: numeric issue numbers like <code>42</code></p>
  </article>
  <article class="backend-card">
    <h3>GitLab</h3>
    <p>Best for project-scoped GitLab issues, labels, notes, issue links, parent-child work items, and Markdown wiki pages.</p>
    <p class="backend-card-meta">IDs: project IID like <code>#42</code></p>
  </article>
  <article class="backend-card">
    <h3>Linear</h3>
    <p>Best for team-scoped Linear issues with labels, states, parent-child issues, and relation links.</p>
    <p class="backend-card-meta">IDs: team issue IDs like <code>ORE-123</code></p>
  </article>
</div>

## Feature + command compatibility

<p class="backend-matrix-intro">
  The command names are the same for every service. The matrix shows where
  they behave the same everywhere and where a service's own data model changes
  what they do.
</p>

<div class="backend-matrix-legend" aria-label="Compatibility legend">
  <span><strong class="backend-status-token" data-status="full">Full</strong> command works completely with that service</span>
  <span><strong class="backend-status-token" data-status="limited">Limited</strong> command works, with limits set by that service</span>
  <span><strong class="backend-status-token" data-status="none">No</strong> not supported for that service: the command fails or returns nothing</span>
</div>

<section class="backend-feature-matrix" aria-label="Feature and command support by service">
  <article class="backend-feature-row">
    <div class="backend-feature-head">
      <h3>Issue lifecycle</h3>
      <p>Create, inspect, update, close, or delete issues.</p>
      <div class="backend-feature-command"><code>track i c</code><code>track i u</code><code>track i rm</code></div>
    </div>
    <div class="backend-feature-cells">
      <div class="backend-feature-cell" data-status="full"><span>YouTrack</span><strong>Full</strong><em>CRUD</em></div>
      <div class="backend-feature-cell" data-status="full"><span>Jira</span><strong>Full</strong><em>CRUD</em></div>
      <div class="backend-feature-cell" data-status="limited"><span>GitHub</span><strong>Limited</strong><em>no delete</em></div>
      <div class="backend-feature-cell" data-status="full"><span>GitLab</span><strong>Full</strong><em>CRUD</em></div>
      <div class="backend-feature-cell" data-status="full"><span>Linear</span><strong>Full</strong><em>CRUD</em></div>
    </div>
  </article>

  <article class="backend-feature-row">
    <div class="backend-feature-head">
      <h3>Search and batch reads</h3>
      <p>Fetch large result sets for reports, cleanup, triage, scripting, and aggregated context.</p>
      <div class="backend-feature-command"><code>track i s "..." --all</code><code>track -o jsonl</code></div>
    </div>
    <div class="backend-feature-cells">
      <div class="backend-feature-cell" data-status="full"><span>YouTrack</span><strong>Full</strong><em>query language</em></div>
      <div class="backend-feature-cell" data-status="full"><span>Jira</span><strong>Full</strong><em>JQL</em></div>
      <div class="backend-feature-cell" data-status="full"><span>GitHub</span><strong>Full</strong><em>search API</em></div>
      <div class="backend-feature-cell" data-status="full"><span>GitLab</span><strong>Full</strong><em>filters</em></div>
      <div class="backend-feature-cell" data-status="full"><span>Linear</span><strong>Full</strong><em>GraphQL</em></div>
    </div>
  </article>

  <article class="backend-feature-row">
    <div class="backend-feature-head">
      <h3>Comments and history</h3>
      <p>Pull conversation context and field transition history into the same CLI output.</p>
      <div class="backend-feature-command"><code>track i cmt</code><code>track i hist</code></div>
    </div>
    <div class="backend-feature-cells">
      <div class="backend-feature-cell" data-status="full"><span>YouTrack</span><strong>Full</strong><em>comments + history</em></div>
      <div class="backend-feature-cell" data-status="full"><span>Jira</span><strong>Full</strong><em>comments + changelog</em></div>
      <div class="backend-feature-cell" data-status="full"><span>GitHub</span><strong>Full</strong><em>comments + events</em></div>
      <div class="backend-feature-cell" data-status="full"><span>GitLab</span><strong>Full</strong><em>notes + events</em></div>
      <div class="backend-feature-cell" data-status="full"><span>Linear</span><strong>Full</strong><em>comments + history</em></div>
    </div>
  </article>

  <article class="backend-feature-row">
    <div class="backend-feature-head">
      <h3>Links and hierarchy</h3>
      <p>Connect work across blockers, related issues, subtasks, and parent-child relationships.</p>
      <div class="backend-feature-command"><code>track i link A B</code><code>track i link A B -t subtask</code></div>
    </div>
    <div class="backend-feature-cells">
      <div class="backend-feature-cell" data-status="full"><span>YouTrack</span><strong>Full</strong><em>native links</em></div>
      <div class="backend-feature-cell" data-status="full"><span>Jira</span><strong>Full</strong><em>links + subtasks</em></div>
      <div class="backend-feature-cell" data-status="limited"><span>GitHub</span><strong>Limited</strong><em>sub-issues only</em></div>
      <div class="backend-feature-cell" data-status="full"><span>GitLab</span><strong>Full</strong><em>links + parent</em></div>
      <div class="backend-feature-cell" data-status="full"><span>Linear</span><strong>Full</strong><em>relations + parent</em></div>
    </div>
  </article>

  <article class="backend-feature-row">
    <div class="backend-feature-head">
      <h3>Tags and labels</h3>
      <p>Each service's tags or labels appear as <code>track</code> tags, for filtering, reporting, and updates.</p>
      <div class="backend-feature-command"><code>track tags ls</code><code>track i u --tag</code></div>
    </div>
    <div class="backend-feature-cells">
      <div class="backend-feature-cell" data-status="full"><span>YouTrack</span><strong>Full</strong><em>tag objects</em></div>
      <div class="backend-feature-cell" data-status="limited"><span>Jira</span><strong>Limited</strong><em>labels auto-create</em></div>
      <div class="backend-feature-cell" data-status="full"><span>GitHub</span><strong>Full</strong><em>labels</em></div>
      <div class="backend-feature-cell" data-status="full"><span>GitLab</span><strong>Full</strong><em>labels</em></div>
      <div class="backend-feature-cell" data-status="full"><span>Linear</span><strong>Full</strong><em>labels</em></div>
    </div>
  </article>

  <article class="backend-feature-row">
    <div class="backend-feature-head">
      <h3>Projects and scope</h3>
      <p>List, look up, or (where the service allows it) create the project that issue commands use by default. On GitHub this is a repository; on Linear, a team.</p>
      <div class="backend-feature-command"><code>track p ls</code><code>track p g</code><code>track p c</code></div>
    </div>
    <div class="backend-feature-cells">
      <div class="backend-feature-cell" data-status="full"><span>YouTrack</span><strong>Full</strong><em>projects</em></div>
      <div class="backend-feature-cell" data-status="limited"><span>Jira</span><strong>Limited</strong><em>no create</em></div>
      <div class="backend-feature-cell" data-status="limited"><span>GitHub</span><strong>Limited</strong><em>repository scope</em></div>
      <div class="backend-feature-cell" data-status="limited"><span>GitLab</span><strong>Limited</strong><em>project scope</em></div>
      <div class="backend-feature-cell" data-status="limited"><span>Linear</span><strong>Limited</strong><em>team scope</em></div>
    </div>
  </article>

  <article class="backend-feature-row">
    <div class="backend-feature-head">
      <h3>Fields</h3>
      <p>Read or update issue fields, keeping each service's own field names.</p>
      <div class="backend-feature-command"><code>track p fields PROJ</code><code>track i u --field</code></div>
    </div>
    <div class="backend-feature-cells">
      <div class="backend-feature-cell" data-status="full"><span>YouTrack</span><strong>Full</strong><em>field admin</em></div>
      <div class="backend-feature-cell" data-status="full"><span>Jira</span><strong>Full</strong><em>system + custom</em></div>
      <div class="backend-feature-cell" data-status="limited"><span>GitHub</span><strong>Limited</strong><em>mapped fields</em></div>
      <div class="backend-feature-cell" data-status="limited"><span>GitLab</span><strong>Limited</strong><em>standard fields</em></div>
      <div class="backend-feature-cell" data-status="limited"><span>Linear</span><strong>Limited</strong><em>mapped fields</em></div>
    </div>
  </article>

  <article class="backend-feature-row">
    <div class="backend-feature-head">
      <h3>Wiki and docs</h3>
      <p>Use the same <code>track wiki</code> commands (also available as <code>track article</code>) for each service's own documentation pages (the YouTrack Knowledge Base, and Confluence through your Jira connection) and for GitHub repository wikis and GitLab project wikis.</p>
      <div class="backend-feature-command"><code>track wiki c --body-file</code><code>track wiki u</code></div>
    </div>
    <div class="backend-feature-cells">
      <div class="backend-feature-cell" data-status="full"><span>YouTrack</span><strong>Full</strong><em>Knowledge Base</em></div>
      <div class="backend-feature-cell" data-status="limited"><span>Jira</span><strong>Limited</strong><em>Confluence, no move</em></div>
      <div class="backend-feature-cell" data-status="limited"><span>GitHub</span><strong>Limited</strong><em>no comments</em></div>
      <div class="backend-feature-cell" data-status="limited"><span>GitLab</span><strong>Limited</strong><em>no comments or move</em></div>
      <div class="backend-feature-cell" data-status="none"><span>Linear</span><strong>No</strong><em>unsupported</em></div>
    </div>
  </article>

  <article class="backend-feature-row">
    <div class="backend-feature-head">
      <h3>Attachments</h3>
      <p>Upload supporting files to issues, issue comments, wiki pages, or wiki comments where the service allows it.</p>
      <div class="backend-feature-command"><code>track i attach</code><code>track wiki attach</code></div>
    </div>
    <div class="backend-feature-cells">
      <div class="backend-feature-cell" data-status="full"><span>YouTrack</span><strong>Full</strong><em>issue + wiki</em></div>
      <div class="backend-feature-cell" data-status="full"><span>Jira</span><strong>Full</strong><em>issue + wiki</em></div>
      <div class="backend-feature-cell" data-status="limited"><span>GitHub</span><strong>Limited</strong><em>wiki only</em></div>
      <div class="backend-feature-cell" data-status="limited"><span>GitLab</span><strong>Limited</strong><em>issue + wiki, linked in page</em></div>
      <div class="backend-feature-cell" data-status="none"><span>Linear</span><strong>No</strong><em>unsupported</em></div>
    </div>
  </article>

  <article class="backend-feature-row">
    <div class="backend-feature-head">
      <h3>Automation & scripting</h3>
      <p>Get structured JSONL output, cache project details locally, and preview changes from a file before applying them.</p>
      <div class="backend-feature-command"><code>track -o jsonl</code><code>track cache refresh</code><code>track apply --dry-run</code></div>
    </div>
    <div class="backend-feature-cells">
      <div class="backend-feature-cell" data-status="full"><span>YouTrack</span><strong>Full</strong><em>JSONL + cache</em></div>
      <div class="backend-feature-cell" data-status="full"><span>Jira</span><strong>Full</strong><em>JSONL + cache</em></div>
      <div class="backend-feature-cell" data-status="full"><span>GitHub</span><strong>Full</strong><em>JSONL + cache</em></div>
      <div class="backend-feature-cell" data-status="full"><span>GitLab</span><strong>Full</strong><em>JSONL + cache</em></div>
      <div class="backend-feature-cell" data-status="full"><span>Linear</span><strong>Full</strong><em>JSONL + cache</em></div>
    </div>
  </article>
</section>

## YouTrack

<section class="backend-detail">
  <div class="backend-detail-main">
    <p>
      YouTrack has the most complete support in <code>track</code>. Issues,
      comments, links, tags, custom fields, field administration, projects, and
      Knowledge Base articles all work through YouTrack's own APIs.
      For links, <code>depends</code> means <code>blocked_by</code>.
      Both <code>required</code> and <code>required-for</code> mean <code>blocks</code>.
    </p>
    <div class="backend-fact-grid">
      <div>
        <h3>Configure</h3>
        <p><code>YOUTRACK_URL</code>, <code>YOUTRACK_TOKEN</code>, optional <code>default_project</code>.</p>
      </div>
      <div>
        <h3>Identifiers</h3>
        <p>Issues use readable IDs such as <code>PROJ-123</code>. Articles use readable Knowledge Base IDs such as <code>KB-A-1</code>.</p>
      </div>
      <div>
        <h3>Search</h3>
        <p>Use YouTrack query syntax, for example <code>project: PROJ #Unresolved</code>.</p>
      </div>
      <div>
        <h3>Good fit</h3>
        <p>Automation that needs issue state, custom fields, tags, links, articles, and project metadata from a single service.</p>
      </div>
    </div>
  </div>
  <aside class="backend-command-panel" aria-label="YouTrack examples">
    <pre><code>track -b yt i s "project: PROJ #Unresolved" --all
track -b yt wiki list -p PROJ --all
track -b yt field list</code></pre>
  </aside>
</section>

## Jira

<section class="backend-detail backend-detail-featured">
  <div class="backend-detail-main">
    <p>
      Jira support targets Jira Cloud and uses Confluence Cloud for the
      <code>track wiki</code> commands. It is especially useful when teams want
      to manage issues and publish documentation with the same commands,
      whether a person or an automated workflow runs them.
    </p>
    <div class="backend-callout">
      <strong>Markdown publishing to Confluence:</strong> page content passed
      with <code>--body-file</code> can be written in Markdown; <code>track</code>
      converts it to Confluence storage format when creating or updating pages.
      Teams can draft a runbook in a code repository, review it as a normal
      file, then publish it without writing Confluence XML by hand.
    </div>
    <div class="backend-fact-grid">
      <div>
        <h3>Configure</h3>
        <p><code>JIRA_URL</code>, <code>JIRA_EMAIL</code>, and <code>JIRA_TOKEN</code>. Authentication uses Basic Auth with email and API token.</p>
      </div>
      <div>
        <h3>Identifiers</h3>
        <p>Issues use Jira keys such as <code>PROJ-123</code>. Confluence pages and spaces use numeric IDs.</p>
      </div>
      <div>
        <h3>Rich text</h3>
        <p>Issue descriptions and comments use Atlassian Document Format. Projected Markdown sets <code>body_lossy: true</code>; prefer <code>--append-body</code> on updates.</p>
      </div>
      <div>
        <h3>Fields and labels</h3>
        <p>Non-core system and custom fields live in <code>attributes</code> (<code>{"kind", "value"}</code>). Jira labels appear in <code>labels</code>.</p>
      </div>
    </div>
  </div>
  <aside class="backend-command-panel" aria-label="Jira examples">
    <pre><code>track -b j i s "project = PROJ AND resolution IS EMPTY" --all
track -b j wiki create -p 65957 -s "Rollback runbook" \
  --body-file ./runbook.md
track -b j wiki update 123456 --body-file ./runbook.md</code></pre>
  </aside>
</section>

### Jira quirks to know

<div class="backend-note-list">
  <p><strong>Confluence path:</strong> for Jira, the <code>track wiki</code> commands use Confluence on the same Atlassian domain, under the <code>/wiki</code> path. Moving Confluence pages with <code>track wiki move</code> is not supported.</p>
  <p><strong>Components:</strong> surfaced as a <code>Components</code> multi-value custom field. Filter by area with JQL such as <code>component = "Rendering"</code>.</p>
  <p><strong>Project creation:</strong> <code>track p c</code> does not work for Jira, because creating a Jira project needs administrator workflows; set up projects in the Jira web interface.</p>
  <p>Create subtasks with <code>--parent</code> or use <code>issue link CHILD PARENT -t child_of</code> for existing issues. Jira maps <code>depends</code> to <code>blocks</code> and both <code>required</code> and <code>required-for</code> to <code>blocked_by</code>.</p>
</div>

## GitHub

<section class="backend-detail">
  <div class="backend-detail-main">
    <p>
      GitHub support is repository-scoped and presents GitHub Issues the same
      way as issues from the other services. Pull requests are left out of
      issue lists, so search results contain only issues.
    </p>
    <div class="backend-fact-grid">
      <div>
        <h3>Configure</h3>
        <p><code>GITHUB_TOKEN</code>, <code>GITHUB_OWNER</code>, <code>GITHUB_REPO</code>, optional <code>GITHUB_API_URL</code>.</p>
      </div>
      <div>
        <h3>Identifiers</h3>
        <p>Use numeric issue numbers such as <code>42</code>. The configured owner/repo supplies the repository scope.</p>
      </div>
      <div>
        <h3>Labels</h3>
        <p>GitHub labels appear as <code>track</code> tags, including label colors.</p>
      </div>
      <div>
        <h3>Hierarchy</h3>
        <p>Sub-issues are supported through GitHub's sub-issues API with <code>--parent</code> or <code>issue link -t subtask/parent</code>.</p>
      </div>
    </div>
  </div>
  <aside class="backend-command-panel" aria-label="GitHub examples">
    <pre><code>track -b gh i g 42 --full
track -b gh i s "is:open label:bug" --all
track -b gh i link 42 43 -t subtask</code></pre>
  </aside>
</section>

### GitHub limits

<div class="backend-note-list">
  <p><strong>No issue deletion:</strong> GitHub does not support deleting issues through the Issues API; close them instead.</p>
  <p><strong>No general issue links:</strong> use comments such as <code>#42</code> for related references unless you are using sub-issues.</p>
  <p><strong>Wiki support:</strong> the <code>track wiki</code> commands use the repository wiki and its Markdown pages. GitHub wiki pages do not support comments.</p>
  <p><strong>Rate limits:</strong> use authenticated requests for reliable automation.</p>
</div>

## GitLab

<section class="backend-detail">
  <div class="backend-detail-main">
    <p>
      GitLab support is project-scoped and uses GitLab REST API v4 for issue
      operations, with GraphQL used where parent-child work item hierarchy is
      required.
    </p>
    <div class="backend-fact-grid">
      <div>
        <h3>Configure</h3>
        <p><code>GITLAB_TOKEN</code>, <code>GITLAB_URL</code>, and <code>GITLAB_PROJECT_ID</code>. The URL should point at <code>/api/v4</code>.</p>
      </div>
      <div>
        <h3>Identifiers</h3>
        <p>Issue commands use the project IID, such as <code>#42</code>, not the global GitLab issue ID.</p>
      </div>
      <div>
        <h3>Labels and notes</h3>
        <p>Labels appear as <code>track</code> tags. GitLab comments are notes; system notes are filtered from comment lists.</p>
      </div>
      <div>
        <h3>Links</h3>
        <p>Use <code>relates_to</code>, <code>blocks</code> or <code>blocked_by</code>. Track sends <code>is_blocked_by</code> to GitLab for <code>blocked_by</code>. The legacy names <code>required</code> and <code>required-for</code> select this direction, while <code>depends</code> means <code>blocks</code>. Use <code>parent_of</code> or <code>child_of</code> for hierarchy.</p>
      </div>
    </div>
  </div>
  <aside class="backend-command-panel" aria-label="GitLab examples">
    <pre><code>track -b gl i g 42 --full
track -b gl i s "state=opened" --all
track -b gl i link 42 43 -t blocks</code></pre>
  </aside>
</section>

### GitLab limits

<div class="backend-note-list">
  <p><strong>No project creation:</strong> configure an existing project with <code>gitlab.project_id</code>.</p>
  <p><strong>Wiki support:</strong> the <code>track wiki</code> commands use GitLab project wiki pages. Wiki comments and moving wiki pages are not supported.</p>
  <p><strong>Project path IDs:</strong> numeric project IDs are simplest, but URL-encoded project paths can also be used where configured.</p>
</div>

## Linear

<section class="backend-detail">
  <div class="backend-detail-main">
    <p>
      Linear support is team-scoped. The CLI's <code>project</code> concept maps
      to a Linear team key, name, or ID; Linear's native Project is an issue
      association that can be set through a field or default config.
    </p>
    <div class="backend-fact-grid">
      <div>
        <h3>Configure</h3>
        <p><code>LINEAR_TOKEN</code>, <code>LINEAR_URL</code>, <code>LINEAR_DEFAULT_TEAM</code>, optional <code>LINEAR_DEFAULT_PROJECT</code>.</p>
      </div>
      <div>
        <h3>Identifiers</h3>
        <p>Use Linear issue IDs such as <code>ORE-123</code>. Team scope comes from <code>default_project</code> or <code>linear.default_team</code>.</p>
      </div>
      <div>
        <h3>Labels and projects</h3>
        <p>Labels appear as <code>track</code> tags. Unknown labels on create/update are rejected. Linear Project can be set with <code>--field "Project=Track CLI"</code>.</p>
      </div>
      <div>
        <h3>Links</h3>
        <p>Use <code>parent_of</code> or <code>child_of</code> for the hierarchy. For dependencies, Linear's legacy <code>depends</code> means <code>blocked_by</code>, and both <code>required</code> and <code>required-for</code> mean <code>blocks</code>. Use the canonical directions in scripts and plans.</p>
      </div>
    </div>
  </div>
  <aside class="backend-command-panel" aria-label="Linear examples">
    <pre><code>track -b lin ORE-123 --full
track -b lin i s "#Open" --all
track -b lin i u ORE-123 --field "Project=Track CLI"</code></pre>
  </aside>
</section>

### Linear limits

<div class="backend-note-list">
  <p><strong>No team creation:</strong> configure an existing Linear team for CLI project scope.</p>
  <p><strong>No wiki support:</strong> for Linear, <code>track wiki list</code>, <code>track wiki search</code>, and <code>track wiki comments</code> return no results, and the other <code>track wiki</code> commands fail.</p>
  <p><strong>Project naming:</strong> Linear Project is not the same thing as the CLI project selector; use the Project field when you mean Linear's native project association.</p>
</div>
