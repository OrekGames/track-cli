use crate::cache::TrackerCache;
use crate::cli::{IssueCommands, OutputFormat, ValidationArgs};
use crate::config::{pack_query_named, require_valid_workflow_pack};
use crate::errors::FieldValidationError;
use crate::lookup::{IssueProject, Lookup, Schema};
use crate::output::{
    Displayable, Fetched, PageTotal, agent_issue_ack, capped_hint, is_agent, output_cap_notice,
    output_json, output_list, output_page_hint, output_progress, output_result,
};
use anyhow::{Context, Result, anyhow};
use serde::Deserialize;
use std::borrow::Cow;
use std::path::Path;
use tracker_core::validation::{
    FieldProblem, ValidationReport, ValidationRules, ValueCheck, check_membership,
    is_state_field_name, resolve_field, validate_fields_with,
};
use tracker_core::{
    Capped, CreateIssue, CustomFieldUpdate, Issue, IssueLink, IssueTracker, ProjectCustomField,
    TrackerError, UpdateIssue, canonical_field_name, fetch_capped, get_max_results,
    unicode_eq_ignore_case,
};

/// How field updates are checked before they are sent. Every mode starts
/// from the backend's own rules ([`IssueTracker::validation_rules`] and
/// [`IssueTracker::check_field_value`]), so no mode refuses a name or value
/// the backend's write path accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ValidationMode {
    /// `--no-validate`: send as given, only warning about names the schema
    /// does not have.
    Off,
    /// Reject what the backend says it would reject or drop, using a schema
    /// that costs nothing extra to get. Never the reason a command fails for
    /// want of a schema.
    Default,
    /// `--validate`: as Default, and also every name must be in the schema
    /// and a value must be one the schema lists whenever it lists any. A
    /// schema that cannot be fetched is an error.
    Strict,
}

/// How the custom fields of one write are built and checked: how hard to
/// try for the issue's project and its schema, and what to do with them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FieldCheck {
    mode: ValidationMode,
    /// Some values are typed from the schema (`--field`, a plan's `fields`),
    /// so it is worth a request.
    typed: bool,
    /// Only a check is wanted (`--dry-run`), so it has to be made: against
    /// the issue the tracker has and a schema it supplies, or not at all.
    dry_run: bool,
}

impl FieldCheck {
    pub(crate) fn new(mode: ValidationMode, typed: bool, dry_run: bool) -> Self {
        Self {
            mode,
            typed,
            // With checks off there is nothing for a dry run to make.
            dry_run: dry_run && mode != ValidationMode::Off,
        }
    }

    /// A schema that cannot be had is an error rather than a skipped check.
    fn needs_schema(self) -> bool {
        self.mode == ValidationMode::Strict || self.dry_run
    }

    /// The schema to build and check against, tried for as hard as this
    /// check asks. `None` when there is none to be had at that price.
    fn schema(self, lookup: &Lookup, project_id: &str) -> Result<Option<Schema>> {
        Ok(if self.needs_schema() {
            Some(
                lookup
                    .schema(project_id)
                    .context("Cannot check the custom fields without the project schema")?,
            )
        } else if self.typed {
            lookup.schema(project_id).ok()
        } else if self.mode == ValidationMode::Default {
            lookup.schema_if_free(project_id)
        } else {
            None
        })
    }

    /// The project of `issue_id`, found as [`Self::schema`] finds a schema.
    /// A dry run asks the tracker, so an issue that does not exist is
    /// reported rather than checked against the project its id names.
    fn issue_project(self, lookup: &Lookup, issue_id: &str) -> Result<Option<IssueProject>> {
        let for_validation = || format!("Failed to fetch issue '{}' for validation", issue_id);
        Ok(if self.dry_run {
            Some(
                lookup
                    .issue_project_live(issue_id)
                    .with_context(for_validation)?,
            )
        } else if self.needs_schema() {
            Some(
                lookup
                    .issue_project(issue_id)
                    .with_context(for_validation)?,
            )
        } else if self.typed {
            lookup.issue_project(issue_id).ok()
        } else if self.mode == ValidationMode::Default {
            lookup.issue_project_if_free(issue_id)
        } else {
            None
        })
    }
}

/// A project schema with the backend's rules for naming its fields: what
/// field updates are typed from, so a name the backend takes as an alias
/// (`State` for `Status`) gets the type of the field it stands for.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FieldTypes<'a> {
    pub rules: &'a ValidationRules,
    pub schema: &'a [ProjectCustomField],
}

impl<'a> FieldTypes<'a> {
    /// The schema field `name` sets, if the schema has it.
    fn field(self, name: &str) -> Option<&'a ProjectCustomField> {
        resolve_field(self.rules, self.schema, name)
    }
}

/// Shared fields for create, update, and batch-update commands.
struct IssueFieldArgs<'a> {
    summary: Option<&'a str>,
    description: Option<&'a str>,
    fields: &'a [String],
    state: Option<&'a str>,
    priority: Option<&'a str>,
    assignee: Option<&'a str>,
    tags: &'a [String],
    parent: Option<&'a str>,
    validation: ValidationArgs,
    dry_run: bool,
    json: Option<&'a str>,
}

impl IssueFieldArgs<'_> {
    fn field_check(&self) -> FieldCheck {
        FieldCheck::new(
            self.validation
                .requested()
                .unwrap_or(ValidationMode::Default),
            !self.fields.is_empty(),
            self.dry_run,
        )
    }

    /// The custom fields these flags set, typed from `types` when given.
    fn custom_fields(&self, types: Option<FieldTypes>) -> Result<Vec<CustomFieldUpdate>> {
        build_custom_fields(self.fields, self.state, self.priority, self.assignee, types)
    }
}

/// Arguments for issue search.
struct SearchArgs<'a> {
    query: Option<&'a str>,
    template: Option<&'a str>,
    project: Option<&'a str>,
    limit: usize,
    skip: usize,
    all: bool,
}

pub fn handle_issue(
    lookup: &Lookup,
    action: &IssueCommands,
    format: OutputFormat,
    default_project: Option<&str>,
    verbose: bool,
    link_mappings: &std::collections::HashMap<String, String>,
    explicit_config: Option<&Path>,
) -> Result<()> {
    let client = lookup.client();
    match action {
        IssueCommands::Get { id, full } => handle_get(client, id, *full, format),
        IssueCommands::Create {
            project,
            summary,
            description,
            body_file,
            fields,
            state,
            priority,
            assignee,
            tags,
            parent,
            validation,
            dry_run,
            json,
        } => {
            let resolved_desc = super::resolve_body(description.as_deref(), body_file.as_deref())?;
            let args = IssueFieldArgs {
                summary: summary.as_deref(),
                description: resolved_desc.as_deref(),
                fields,
                state: state.as_deref(),
                priority: priority.as_deref(),
                assignee: assignee.as_deref(),
                tags,
                parent: parent.as_deref(),
                validation: *validation,
                dry_run: *dry_run,
                json: json.as_deref(),
            };
            handle_create(
                lookup,
                &args,
                project.as_deref(),
                format,
                default_project,
                verbose,
            )
        }
        IssueCommands::Update {
            ids,
            summary,
            description,
            body_file,
            fields,
            state,
            priority,
            assignee,
            tags,
            parent,
            validation,
            dry_run,
            json,
        } => {
            let resolved_desc = super::resolve_body(description.as_deref(), body_file.as_deref())?;
            let args = IssueFieldArgs {
                summary: summary.as_deref(),
                description: resolved_desc.as_deref(),
                fields,
                state: state.as_deref(),
                priority: priority.as_deref(),
                assignee: assignee.as_deref(),
                tags,
                parent: parent.as_deref(),
                validation: *validation,
                dry_run: *dry_run,
                json: json.as_deref(),
            };
            handle_update_batch(lookup, ids, &args, format, verbose)
        }
        IssueCommands::Search {
            query,
            template,
            project,
            limit,
            skip,
            all,
        } => {
            let args = SearchArgs {
                query: query.as_deref(),
                template: template.as_deref(),
                project: project.as_deref(),
                limit: *limit,
                skip: *skip,
                all: *all,
            };
            handle_search(client, &args, format, default_project, explicit_config)
        }
        IssueCommands::Inspect {
            ids,
            ids_file,
            query,
            template,
            project,
            limit,
            skip,
            all,
            include,
            jsonl,
            strict,
        } => {
            let args = super::inspect::InspectArgs {
                ids,
                ids_file: ids_file.as_deref(),
                query: query.as_deref(),
                template: template.as_deref(),
                project: project.as_deref(),
                limit: *limit,
                skip: *skip,
                all: *all,
                include,
                jsonl: *jsonl,
                strict: *strict,
            };
            super::inspect::handle_inspect(
                client,
                &args,
                format,
                default_project,
                link_mappings,
                explicit_config,
            )
        }
        IssueCommands::Delete { ids } => handle_delete_batch(client, ids, format),
        IssueCommands::Attachments { id } => handle_attachments(client, id, format),
        IssueCommands::Attach {
            id,
            paths,
            name,
            mime_type,
            comment,
            silent,
        } => handle_attach(
            client,
            id,
            paths,
            name.as_deref(),
            mime_type.as_deref(),
            comment.as_deref(),
            *silent,
            format,
        ),
        IssueCommands::Comment {
            id,
            text,
            body_file,
            attach,
            name,
            mime_type,
            silent,
        } => {
            let resolved_text = super::resolve_body(text.as_deref(), body_file.as_deref())?
                .ok_or_else(|| anyhow!("Comment text is required"))?;
            handle_comment(
                client,
                id,
                &resolved_text,
                attach,
                name.as_deref(),
                mime_type.as_deref(),
                *silent,
                format,
            )
        }
        IssueCommands::Comments { id, limit, all } => {
            handle_comments(client, id, *limit, *all, format)
        }
        IssueCommands::History { id, field, since } => {
            handle_history(client, id, field.as_deref(), since.as_deref(), format)
        }
        IssueCommands::Link {
            source,
            target,
            link_type,
        } => handle_link(client, source, target, link_type, format),
        IssueCommands::Unlink { source, link_id } => handle_unlink(client, source, link_id, format),
        IssueCommands::Start { ids, field, state } => {
            let request = StateRequest {
                state: state.as_deref().unwrap_or(client.default_start_state()),
                explicit: state.is_some(),
                completing: false,
            };
            handle_state_transition_batch(lookup, ids, field.as_deref(), request, "started", format)
        }
        IssueCommands::Complete { ids, field, state } => {
            let request = StateRequest {
                state: state.as_deref().unwrap_or(client.default_complete_state()),
                explicit: state.is_some(),
                completing: true,
            };
            handle_state_transition_batch(
                lookup,
                ids,
                field.as_deref(),
                request,
                "completed",
                format,
            )
        }
    }
}

/// Comments `issue get --full` prints in agent mode before pointing at
/// `issue comments --all` for the rest.
const AGENT_FULL_COMMENTS: usize = 20;

/// Record issue access in the cache for LRU tracking
fn record_issue_access(issue: &Issue) {
    // Load only the runtime shard, update, and save just that shard
    if let Ok(mut cache) = TrackerCache::load(None) {
        let _ = cache.ensure_runtime_shards();
        cache.record_issue_access(issue);
        let _ = cache.save_runtime(None);
    }
}

pub(crate) fn handle_get(
    client: &dyn IssueTracker,
    id: &str,
    full: bool,
    format: OutputFormat,
) -> Result<()> {
    let issue = client
        .get_issue(id)
        .with_context(|| format!("Failed to fetch issue '{}'", id))?;

    // Record access for LRU tracking
    record_issue_access(&issue);

    if !full {
        output_result(&issue, format)?;
        return Ok(());
    }

    // Fetch additional context for full view
    let links = client
        .get_issue_links(id)
        .with_context(|| format!("Failed to fetch links for '{}'", id))?;

    // The whole thread, up to the cap: `get_comments` is only a first page
    // on most backends, and the views below show the newest comments.
    let Capped {
        items: comments,
        capped,
    } = fetch_capped(get_max_results(), |max| client.get_all_comments(id, max))
        .with_context(|| format!("Failed to fetch comments for '{}'", id))?;
    let capped_at = capped.then_some(comments.len());

    match format {
        OutputFormat::Json => {
            // Build a comprehensive JSON structure
            let mut full_issue = serde_json::json!({
                "issue": issue,
                "links": links,
                "comments": comments
            });
            if let Some(cap) = capped_at {
                full_issue["comments_capped_at"] = cap.into();
                eprintln!("{}", capped_hint(cap, cap, false));
            }
            output_json(&full_issue)?;
        }
        OutputFormat::Text if is_agent() => {
            println!("{}", issue.display_agent());
            let linked: usize = links.iter().map(|link| link.issues.len()).sum();
            if linked > 0 {
                println!("links ({linked}):");
                for link in &links {
                    let relation = link_relation(link);
                    for other in &link.issues {
                        println!(
                            "{} {}  {}  (link id {})",
                            relation,
                            other.id_readable.as_deref().unwrap_or(&other.id),
                            other.summary.as_deref().unwrap_or(""),
                            link.id
                        );
                    }
                }
            }
            if !comments.is_empty() {
                // Whole comments, newest last. Past a point the rest is
                // named, not dropped.
                let shown = comments.len().min(AGENT_FULL_COMMENTS);
                if let Some(cap) = capped_at {
                    // The fetch stopped at the cap, so its tail is not the
                    // newest comments.
                    println!(
                        "comments ({shown} of the first {cap}; more exist past \
                         TRACK_MAX_RESULTS={cap}, so these are not the newest: \
                         raise TRACK_MAX_RESULTS):"
                    );
                } else if shown < comments.len() {
                    println!(
                        "comments (last {shown} of {}; all: track i comments {id} --all):",
                        comments.len()
                    );
                } else {
                    println!("comments ({shown}):");
                }
                for comment in &comments[comments.len() - shown..] {
                    println!("{}", comment.display_agent());
                }
            }
        }
        OutputFormat::Text => {
            use colored::Colorize;
            // Print issue details
            output_result(&issue, format)?;

            // Print links
            if !links.is_empty() {
                println!("\n  {}:", "Links".dimmed());
                for link in &links {
                    let description = link_relation(link);
                    for linked_issue in &link.issues {
                        let linked_id = linked_issue
                            .id_readable
                            .as_deref()
                            .unwrap_or(&linked_issue.id);
                        let linked_summary = linked_issue.summary.as_deref().unwrap_or("");
                        println!(
                            "    {} {} - {}",
                            description.dimmed(),
                            linked_id.cyan(),
                            linked_summary
                        );
                    }
                }
            }

            // Print comments
            if !comments.is_empty() {
                let recent_comments: Vec<_> = comments.iter().rev().take(5).collect();
                match capped_at {
                    Some(cap) => {
                        println!(
                            "\n  {} ({} of the first {cap}; more exist past the cap):",
                            "Comments".dimmed(),
                            recent_comments.len()
                        );
                        eprintln!("{}", capped_hint(cap, cap, false));
                    }
                    None => println!(
                        "\n  {} ({} total):",
                        "Recent Comments".dimmed(),
                        comments.len()
                    ),
                }
                for comment in recent_comments.iter().rev() {
                    let author = comment
                        .author
                        .as_ref()
                        .map(|a| a.login.as_str())
                        .unwrap_or("unknown");
                    let date = comment
                        .created
                        .map(|d| d.format("%Y-%m-%d %H:%M").to_string())
                        .unwrap_or_default();
                    println!("\n    [{}] {} wrote:", date.dimmed(), author.cyan());
                    for line in comment.text.lines().take(3) {
                        println!("      {}", line);
                    }
                    if comment.text.lines().count() > 3 {
                        println!("      ...");
                    }
                }
            }
        }
    }
    Ok(())
}

/// How `link` reads from the issue it was fetched for: the phrase for its
/// direction ("is blocked by", "blocks"), or the link type's name.
fn link_relation(link: &IssueLink) -> &str {
    let phrase = match link.direction.as_deref() {
        Some("INWARD") => link.link_type.target_to_source.as_deref(),
        Some("OUTWARD") => link.link_type.source_to_target.as_deref(),
        _ => None,
    };
    phrase.unwrap_or(&link.link_type.name)
}

fn handle_create(
    lookup: &Lookup,
    args: &IssueFieldArgs,
    project: Option<&str>,
    format: OutputFormat,
    default_project: Option<&str>,
    verbose: bool,
) -> Result<()> {
    let create = if let Some(payload) = args.json {
        parse_create_payload(lookup, payload)?
    } else {
        // Try CLI flag first, then fall back to config default_project
        let project_input = project
            .or(default_project)
            .ok_or_else(|| {
                anyhow!(
                    "Project is required. Use -p/--project or set a default with 'track config project <ID>'"
                )
            })?
            .to_string();
        let summary = args.summary.ok_or_else(|| anyhow!("Summary is required"))?;

        // Resolve project shortName to internal ID
        let project_id = lookup.project_id(&project_input)?;
        let custom_fields = build_and_check(lookup, &project_id, args.field_check(), |types| {
            args.custom_fields(types)
        })?;

        CreateIssue {
            project_id,
            summary: summary.to_string(),
            description: args.description.map(|s| s.to_string()),
            custom_fields,
            tags: args.tags.to_vec(),
            parent: args.parent.map(|s| s.to_string()),
        }
    };

    if args.dry_run {
        match format {
            OutputFormat::Json => {
                let response = serde_json::json!({
                    "valid": true,
                    "message": "Validation passed",
                    "fields_validated": create.custom_fields.len(),
                });
                output_json(&response)?;
            }
            OutputFormat::Text => {
                use colored::Colorize;
                println!("{}", "Validation passed".green().bold());
                println!(
                    "  {} custom fields validated against project schema",
                    create.custom_fields.len()
                );
            }
        }
        return Ok(());
    }

    let issue = lookup.create_issue(&create)?;

    let warnings = verify_issue_create(&create, &issue);
    crate::output::output_verification_warnings(&warnings, format);

    // The change summary is text-only; JSON stdout must hold only the issue.
    if verbose && format == OutputFormat::Text {
        crate::output::output_change_summary(None, &issue, None, Some(&create), format);
        println!();
    }

    if format == OutputFormat::Text && is_agent() {
        println!("{}", agent_issue_ack("created", &issue));
    } else {
        output_result(&issue, format)?;
    }

    Ok(())
}

fn handle_update(
    lookup: &Lookup,
    id: &str,
    args: &IssueFieldArgs,
    format: OutputFormat,
    verbose: bool,
) -> Result<()> {
    let client = lookup.client();

    if args.dry_run {
        let (update, _) = build_checked_update(lookup, id, args, None)?;
        return output_update_dry_run(id, update.custom_fields.len(), format);
    }

    // Fetch old state if verbose for diffing
    let old_issue = if verbose {
        client.get_issue(id).ok()
    } else {
        None
    };

    let (update, issue) = send_update(lookup, id, args)?;

    let warnings = verify_issue_update(&update, &issue);
    crate::output::output_verification_warnings(&warnings, format);

    // The change summary is text-only; JSON stdout must hold only the issue.
    if verbose && format == OutputFormat::Text {
        crate::output::output_change_summary(
            old_issue.as_ref(),
            &issue,
            Some(&update),
            None,
            format,
        );
        println!();
    }

    if format == OutputFormat::Text && is_agent() {
        println!("{}", agent_issue_ack("updated", &issue));
    } else {
        output_result(&issue, format)?;
    }
    Ok(())
}

/// Build the update for `id`, check it, and send it.
///
/// When the issue's project was read off its id and the tracker refuses the
/// update, the issue may have moved to another project: the update is then
/// rebuilt against the project the tracker reports and sent once more (see
/// [`moved_project`]).
fn send_update(lookup: &Lookup, id: &str, args: &IssueFieldArgs) -> Result<(UpdateIssue, Issue)> {
    let send = |update: UpdateIssue| -> Result<(UpdateIssue, Issue)> {
        let issue = lookup
            .client()
            .update_issue(id, &update)
            .with_context(|| format!("Failed to update issue '{}'", id))?;
        Ok((update, issue))
    };
    let (update, project) = build_checked_update(lookup, id, args, None)?;
    let err = match send(update) {
        Ok(sent) => return Ok(sent),
        Err(err) => err,
    };
    match project.and_then(|project| moved_project(lookup, id, &project, &err)) {
        Some(actual) => send(build_checked_update(lookup, id, args, Some(actual))?.0),
        None => Err(err),
    }
}

/// The update `args` describe for `id`, with its custom fields typed from
/// the project schema and checked as the validation mode asks. The schema
/// is `known_project`'s when given. Also returns the project the schema was
/// taken from, when one was needed.
fn build_checked_update(
    lookup: &Lookup,
    id: &str,
    args: &IssueFieldArgs,
    known_project: Option<IssueProject>,
) -> Result<(UpdateIssue, Option<IssueProject>)> {
    if let Some(payload) = args.json {
        return Ok((parse_update_payload(payload)?, None));
    }

    let (custom_fields, project) =
        build_issue_fields(lookup, id, known_project, args.field_check(), |types| {
            args.custom_fields(types)
        })?;

    Ok((
        UpdateIssue {
            summary: args.summary.map(|s| s.to_string()),
            description: args.description.map(|s| s.to_string()),
            custom_fields,
            tags: args.tags.to_vec(),
            parent: args.parent.map(|s| s.to_string()),
        },
        project,
    ))
}

/// The project `issue_id` is really in, when a step that used `assumed`
/// failed with `err` and the wrong project could be why.
///
/// This is the one place that decides when a project read off an issue id
/// gets a second, live opinion. An issue moved to another project keeps
/// answering to its old id, so a derived project can be wrong; one taken
/// from the tracker cannot. Nor is the tracker asked when `err` says it
/// could not be reached, was overloaded, or refused the credentials: the
/// question would fail the same way. `None` also when the tracker agrees
/// with `assumed`, so the caller's error stands.
fn moved_project(
    lookup: &Lookup,
    issue_id: &str,
    assumed: &IssueProject,
    err: &anyhow::Error,
) -> Option<IssueProject> {
    let unanswerable = err
        .chain()
        .filter_map(|cause| cause.downcast_ref::<TrackerError>())
        .any(|cause| cause.retryable() || cause.code() == "auth");
    if !assumed.derived || unanswerable {
        return None;
    }
    lookup
        .issue_project_live(issue_id)
        .ok()
        .filter(|actual| actual.id != assumed.id)
}

/// Build and check the custom fields of an update to `issue_id`.
///
/// The schema comes from the issue's project: `known_project` when the
/// caller knows it, otherwise as `check` finds it, from the cache when it
/// can be. If the fields are then rejected and the project may be the wrong
/// one ([`moved_project`]), they are built and checked once more against
/// the project the tracker reports.
pub(crate) fn build_issue_fields<F>(
    lookup: &Lookup,
    issue_id: &str,
    known_project: Option<IssueProject>,
    check: FieldCheck,
    build: F,
) -> Result<(Vec<CustomFieldUpdate>, Option<IssueProject>)>
where
    F: Fn(Option<FieldTypes>) -> Result<Vec<CustomFieldUpdate>>,
{
    let unchecked = build(None)?;
    if unchecked.is_empty() {
        return Ok((unchecked, None));
    }
    let project = match known_project {
        Some(project) => Some(project),
        None => check.issue_project(lookup, issue_id)?,
    };
    let Some(project) = project else {
        return Ok((unchecked, None));
    };

    match build_and_check(lookup, &project.id, check, &build) {
        Ok(fields) => Ok((fields, Some(project))),
        Err(err) => match moved_project(lookup, issue_id, &project, &err) {
            Some(actual) => {
                let fields = build_and_check(lookup, &actual.id, check, &build)?;
                Ok((fields, Some(actual)))
            }
            None => Err(err),
        },
    }
}

/// Build custom field updates against `project_id`'s schema and check them.
///
/// `build` turns a schema (or none) into updates; it runs again if the
/// schema has to be re-read. The cheapest schema `check` allows is tried
/// first. If that one came from the cache and the updates do not pass, the
/// live schema gets the final word, so a stale cache cannot reject what the
/// tracker would accept.
pub(crate) fn build_and_check<F>(
    lookup: &Lookup,
    project_id: &str,
    check: FieldCheck,
    build: F,
) -> Result<Vec<CustomFieldUpdate>>
where
    F: Fn(Option<FieldTypes>) -> Result<Vec<CustomFieldUpdate>>,
{
    let unchecked = build(None)?;
    if unchecked.is_empty() {
        return Ok(unchecked);
    }
    let Some(schema) = check.schema(lookup, project_id)? else {
        return Ok(unchecked);
    };
    let client = lookup.client();
    let rules = client.validation_rules();
    let build_checked = |schema: &[ProjectCustomField]| {
        let fields = build(Some(FieldTypes {
            rules: &rules,
            schema,
        }))?;
        let report = evaluate_fields(client, schema, &fields, check.mode);
        anyhow::Ok((fields, report))
    };

    let (fields, report) = build_checked(&schema)?;
    if !(worth_a_live_schema(&rules, &report) && lookup.schema_may_be_stale(project_id)) {
        report_into_result(report, check.mode)?;
        return Ok(fields);
    }

    match lookup.schema_live(project_id) {
        Ok(live) => {
            let (fields, report) = build_checked(&live)?;
            report_into_result(report, check.mode)?;
            Ok(fields)
        }
        Err(err) if check.needs_schema() => {
            Err(err).context("Cannot check the custom fields without the project schema")
        }
        // The cached schema objected and the live one is out of reach: the
        // objection cannot be confirmed, so the tracker gets to decide.
        Err(_) => {
            print_warnings(&report.warnings, check.mode);
            Ok(fields)
        }
    }
}

/// Whether what a cached schema made of the updates deserves a second,
/// live look: it rejected something, or, on a backend whose schema lists
/// every field it takes, it could not place a name. That name may be a field
/// added since the schema was cached, and typed wrongly for want of it. On a
/// backend that takes fields its schema does not list (Jira), a fresh schema
/// would not place it either, so it is not worth a request every run.
fn worth_a_live_schema(rules: &ValidationRules, report: &ValidationReport) -> bool {
    !report.errors.is_empty()
        || (rules.names_exhaustive
            && report
                .warnings
                .iter()
                .any(|problem| matches!(problem, FieldProblem::UnknownField { .. })))
}

/// Check `updates` against `schema` as `mode` asks, without reporting yet.
///
/// Each mode is [`validate_fields_with`] under the backend's own rules, so
/// aliases, read-only fields and the backend's value mappings (GitHub's
/// `done` for `closed`) count in all of them. Strict adds only that every
/// name must be in the schema and that a value the backend cannot judge
/// must be one the schema lists. Off keeps only the names the schema does
/// not have, as warnings.
fn evaluate_fields(
    client: &dyn IssueTracker,
    schema: &[ProjectCustomField],
    updates: &[CustomFieldUpdate],
    mode: ValidationMode,
) -> ValidationReport {
    let rules = client.validation_rules();
    match mode {
        ValidationMode::Default => validate_fields_with(&rules, schema, updates, |field, value| {
            client.check_field_value(field, value)
        }),
        ValidationMode::Strict => validate_fields_with(
            &ValidationRules {
                names_exhaustive: true,
                ..rules
            },
            schema,
            updates,
            |field, value| match client.check_field_value(field, value) {
                ValueCheck::Unknown => check_membership(field, value),
                verdict => verdict,
            },
        ),
        ValidationMode::Off => validate_fields_with(
            &ValidationRules {
                names_exhaustive: false,
                read_only_fields: &[],
                ..rules
            },
            schema,
            updates,
            |_, _| ValueCheck::Unknown,
        ),
    }
}

/// Print a check's warnings to stderr and turn any errors into a failure.
fn report_into_result(report: ValidationReport, mode: ValidationMode) -> Result<()> {
    print_warnings(&report.warnings, mode);
    if report.errors.is_empty() {
        Ok(())
    } else {
        Err(FieldValidationError {
            problems: report.errors,
        }
        .into())
    }
}

fn print_warnings(warnings: &[FieldProblem], mode: ValidationMode) {
    for warning in warnings {
        match warning {
            // With checks off, a name the schema lacks is all there is to
            // say: the tracker is likely to drop it without a word.
            FieldProblem::UnknownField { name, .. } if mode == ValidationMode::Off => eprintln!(
                "Warning: field '{}' not found in project schema. \
                 The update may be silently ignored by the server. \
                 Use 'track project fields <PROJECT>' to see available fields.",
                name
            ),
            _ => eprintln!(
                "Warning: {} The server may ignore it; --validate makes this an error.",
                warning
            ),
        }
    }
}

fn output_update_dry_run(id: &str, fields_validated: usize, format: OutputFormat) -> Result<()> {
    match format {
        OutputFormat::Json => {
            output_json(&serde_json::json!({
                "valid": true,
                "message": "Validation passed",
                "issue": id,
                "fields_validated": fields_validated,
            }))?;
        }
        OutputFormat::Text => {
            use colored::Colorize;
            println!("{}", "Validation passed".green().bold());
            println!(
                "  {} custom fields validated for issue {}",
                fields_validated,
                id.cyan()
            );
        }
    }
    Ok(())
}

/// Build a list of custom field updates from CLI arguments.
///
/// When `types` is provided, each field's type is detected from the project
/// schema so that state fields, user fields, and enum fields get the correct
/// `$type` discriminator. Without schema info, generic `--field` arguments
/// default to SingleEnum.
pub(crate) fn build_custom_fields(
    fields: &[String],
    state: Option<&str>,
    priority: Option<&str>,
    assignee: Option<&str>,
    types: Option<FieldTypes>,
) -> Result<Vec<CustomFieldUpdate>> {
    let mut custom_fields = Vec::new();

    // Parse generic field=value pairs with type detection
    for field in fields {
        let (name, value) = parse_field_value(field)?;

        custom_fields.push(build_custom_field_update(name, vec![value], false, types));
    }

    custom_fields.extend(shorthand_field_updates(state, priority, assignee));
    Ok(custom_fields)
}

/// Updates for the `state`, `priority`, and `assignee` shorthands, which
/// target the conventional "State", "Priority", and "Assignee" fields.
pub(crate) fn shorthand_field_updates(
    state: Option<&str>,
    priority: Option<&str>,
    assignee: Option<&str>,
) -> impl Iterator<Item = CustomFieldUpdate> {
    let state = state.map(|value| CustomFieldUpdate::State {
        name: "State".to_string(),
        value: value.to_string(),
    });
    let priority = priority.map(|value| CustomFieldUpdate::SingleEnum {
        name: "Priority".to_string(),
        value: value.to_string(),
    });
    let assignee = assignee.map(|login| CustomFieldUpdate::SingleUser {
        name: "Assignee".to_string(),
        login: login.to_string(),
    });
    state.into_iter().chain(priority).chain(assignee)
}

/// The update setting field `name` to `values`, typed from the schema field
/// it names (directly or through a backend alias) when `types` is given.
/// The name is kept as written: the backends resolve aliases themselves.
pub(crate) fn build_custom_field_update(
    name: String,
    values: Vec<String>,
    force_multi: bool,
    types: Option<FieldTypes>,
) -> CustomFieldUpdate {
    if force_multi {
        return CustomFieldUpdate::MultiEnum { name, values };
    }

    let value = values.into_iter().next().unwrap_or_default();
    let detected_type = types
        .and_then(|types| types.field(&name))
        .map(|f| f.field_type.as_str());

    match detected_type {
        Some(ft) if ft.contains("state") => CustomFieldUpdate::State { name, value },
        Some(ft) if ft.contains("user") => CustomFieldUpdate::SingleUser { name, login: value },
        // enum[*] = multi-enum, supports comma-separated values for CLI parity.
        Some(ft) if ft.contains("enum[*]") || ft.contains("multi-enum") => {
            let values = value.split(',').map(|v| v.trim().to_string()).collect();
            CustomFieldUpdate::MultiEnum { name, values }
        }
        _ => CustomFieldUpdate::SingleEnum { name, value },
    }
}

/// Parse a "Name=Value" string into (name, value) tuple
fn parse_field_value(input: &str) -> Result<(String, String)> {
    let parts: Vec<&str> = input.splitn(2, '=').collect();
    if parts.len() != 2 {
        return Err(anyhow!(
            "Invalid field format '{}'. Expected 'FIELD=VALUE'",
            input
        ));
    }
    let name = parts[0].trim();
    let value = parts[1].trim();
    if name.is_empty() || value.is_empty() {
        return Err(anyhow!(
            "Invalid field format '{}'. Name and value cannot be empty",
            input
        ));
    }
    Ok((name.to_string(), value.to_string()))
}

#[derive(Deserialize)]
struct CreateIssuePayload {
    project: ProjectInput,
    summary: String,
    description: Option<String>,
    #[serde(default, rename = "customFields")]
    custom_fields: Vec<serde_json::Value>,
    #[serde(default)]
    tags: Vec<TagInput>,
    parent: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ProjectInput {
    Id { id: String },
    Value(String),
}

#[derive(Deserialize)]
struct TagInput {
    #[serde(default)]
    name: Option<String>,
}

#[derive(Deserialize)]
struct UpdateIssuePayload {
    summary: Option<String>,
    description: Option<String>,
    #[serde(default, rename = "customFields")]
    custom_fields: Vec<serde_json::Value>,
    #[serde(default)]
    tags: Vec<TagInput>,
    parent: Option<String>,
}

fn parse_create_payload(lookup: &Lookup, payload: &str) -> Result<CreateIssue> {
    let parsed: CreateIssuePayload =
        serde_json::from_str(payload).context("Invalid JSON payload for issue create")?;

    let project_input = match parsed.project {
        ProjectInput::Id { id } => id,
        ProjectInput::Value(id) => id,
    };

    // Resolve project ID
    let project_id = lookup.project_id(&project_input)?;

    // Parse custom fields from raw JSON
    let custom_fields = parse_custom_fields_json(&parsed.custom_fields)?;

    // Parse tags
    let tags: Vec<String> = parsed.tags.into_iter().filter_map(|t| t.name).collect();

    Ok(CreateIssue {
        project_id,
        summary: parsed.summary,
        description: parsed.description,
        custom_fields,
        tags,
        parent: parsed.parent,
    })
}

fn parse_update_payload(payload: &str) -> Result<UpdateIssue> {
    let parsed: UpdateIssuePayload =
        serde_json::from_str(payload).context("Invalid JSON payload for issue update")?;

    // Parse custom fields from raw JSON
    let custom_fields = parse_custom_fields_json(&parsed.custom_fields)?;

    // Parse tags
    let tags: Vec<String> = parsed.tags.into_iter().filter_map(|t| t.name).collect();

    // Require at least one field to be updated
    if parsed.summary.is_none()
        && parsed.description.is_none()
        && custom_fields.is_empty()
        && tags.is_empty()
        && parsed.parent.is_none()
    {
        return Err(anyhow!(
            "Issue update JSON payload must include at least one field to update"
        ));
    }

    Ok(UpdateIssue {
        summary: parsed.summary,
        description: parsed.description,
        custom_fields,
        tags,
        parent: parsed.parent,
    })
}

/// Parse custom fields from raw JSON values
pub(crate) fn parse_custom_fields_json(
    fields: &[serde_json::Value],
) -> Result<Vec<CustomFieldUpdate>> {
    let mut result = Vec::new();

    for field in fields {
        let field_type = field
            .get("$type")
            .and_then(|v| v.as_str())
            .unwrap_or("SingleEnumIssueCustomField");

        let name = field
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("Custom field missing 'name'"))?
            .to_string();

        let custom_field = match field_type {
            "StateIssueCustomField" => {
                let value = field
                    .get("value")
                    .and_then(|v| v.get("name"))
                    .and_then(|n| n.as_str())
                    .unwrap_or("")
                    .to_string();
                CustomFieldUpdate::State { name, value }
            }
            "SingleUserIssueCustomField" => {
                let login = field
                    .get("value")
                    .and_then(|v| v.get("login"))
                    .and_then(|l| l.as_str())
                    .unwrap_or("")
                    .to_string();
                CustomFieldUpdate::SingleUser { name, login }
            }
            "MultiEnumIssueCustomField" => {
                let values = field
                    .get("value")
                    .and_then(|v| v.as_array())
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|item| {
                                item.get("name")
                                    .and_then(|name| name.as_str())
                                    .map(String::from)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                CustomFieldUpdate::MultiEnum { name, values }
            }
            _ => {
                // Default to SingleEnum for unknown types
                let value = field
                    .get("value")
                    .and_then(|v| v.get("name"))
                    .and_then(|n| n.as_str())
                    .unwrap_or("")
                    .to_string();
                CustomFieldUpdate::SingleEnum { name, value }
            }
        };

        result.push(custom_field);
    }

    Ok(result)
}

fn handle_search(
    client: &dyn IssueTracker,
    args: &SearchArgs,
    format: OutputFormat,
    default_project: Option<&str>,
    explicit_config: Option<&Path>,
) -> Result<()> {
    // Resolve query from template if needed
    let actual_query = resolve_search_query(
        args.query,
        args.template,
        args.project,
        default_project,
        explicit_config,
    )?;

    let (issues, inline_total, fetched) = if args.all {
        // Auto-paginate; backends with cursor-based search override
        // search_all_issues with a native cursor walk.
        let res = fetch_capped(get_max_results(), |max| {
            client.search_all_issues(&actual_query, max)
        })
        .context("Failed to search issues (pagination)")?;
        output_progress(&format!("Fetched {} issues", res.items.len()), format);
        let fetched = Fetched::from_all(Some(&res));
        (res.items, None, fetched)
    } else {
        let result = client
            .search_issues(&actual_query, args.limit, args.skip)
            .context("Failed to search issues")?;
        (result.items, result.total, Fetched::Page)
    };

    // Record first result for quick access tracking (if any)
    if let Some(first) = issues.first() {
        record_issue_access(first);
    }

    // Total, when known — priority cascade: inline total > cached total
    let total = if args.all {
        None
    } else {
        inline_total.map(PageTotal::Live).or_else(|| {
            try_cached_count(&actual_query, args.skip)
                .map(|(count, age)| PageTotal::Cached { count, age })
        })
    };

    // `--select` projects inside `output_json`; text mode rejects it before
    // dispatch. `-o agent` prints one line per issue; descriptions are a
    // `track <ID>` away.
    output_list(&issues, format)?;
    output_page_hint(issues.len(), args.limit, args.skip, total, fetched);

    Ok(())
}

/// Try to match a search query against cached template counts.
/// Returns (count, age_string) if the query matches a known template for a known project.
fn try_cached_count(query: &str, skip: usize) -> Option<(u64, String)> {
    // Only useful on first page — cached counts represent totals
    if skip > 0 {
        return None;
    }
    let cache = TrackerCache::load_all(None).ok()?;
    let age = cache.age_string();

    // Check if the query matches any expanded template
    for project in &cache.projects {
        for template in cache.templates_for(Some(&project.short_name)) {
            let expanded = template.query.replace("{PROJECT}", &project.short_name);
            if unicode_eq_ignore_case(&expanded, query)
                && let Some(count) = cache.get_issue_count(&project.short_name, &template.name)
            {
                return Some((count, age));
            }
        }
    }
    None
}

/// Resolve search query from either direct query or template
pub(crate) fn resolve_search_query(
    query: Option<&str>,
    template: Option<&str>,
    project: Option<&str>,
    default_project: Option<&str>,
    explicit_config: Option<&Path>,
) -> Result<String> {
    match (query, template) {
        (Some(q), _) => Ok(q.to_string()),
        (None, Some(tmpl)) => {
            resolve_template_query(tmpl, project, default_project, explicit_config)
        }
        (None, None) => Err(anyhow!("Either a search query or --template is required")),
    }
}

fn resolve_template_query(
    tmpl: &str,
    project: Option<&str>,
    default_project: Option<&str>,
    explicit_config: Option<&Path>,
) -> Result<String> {
    let loaded = require_valid_workflow_pack(explicit_config)?;

    if let Some(loaded) = &loaded
        && let Some(pack_query) = pack_query_named(&loaded.pack, tmpl)
    {
        return expand_template_query(
            &pack_query.query,
            tmpl,
            project,
            loaded.pack.default_project.as_deref(),
            default_project,
        );
    }

    // Built-ins are fitted to the project they are run for, when its schema
    // is cached: the project's own state field and the values it really has.
    let mut cache = TrackerCache::load(None)?;
    let target = project.or(default_project);
    let templates = cache.templates_for_project(target).to_vec();
    if let Some(template_def) = templates
        .iter()
        .find(|qt| unicode_eq_ignore_case(&qt.name, tmpl))
    {
        return expand_template_query(&template_def.query, tmpl, project, None, default_project);
    }

    let mut available: Vec<&str> = Vec::new();
    if let Some(loaded) = &loaded {
        available.extend(loaded.pack.queries.iter().map(|query| query.name.as_str()));
    }
    available.extend(templates.iter().map(|t| t.name.as_str()));
    // A built-in can be missing for one project only: its schema has none
    // of the values the template stands for.
    if let Some(target) = target
        && cache
            .query_templates
            .iter()
            .any(|qt| unicode_eq_ignore_case(&qt.name, tmpl))
    {
        return Err(crate::errors::CliError::new(
            crate::errors::CliCode::TemplateNotFound,
            format!(
                "Template '{}' does not apply to project {}: its fields have no matching values. Available templates: {}",
                tmpl,
                target,
                available.join(", ")
            ),
        )
        .with_hint("Search with an explicit query instead; `track prime` shows this project's values.")
        .into());
    }
    Err(crate::errors::CliError::new(
        crate::errors::CliCode::TemplateNotFound,
        format!(
            "Template '{}' not found. Available templates: {}",
            tmpl,
            if available.is_empty() {
                "(none - run 'track cache refresh' or add a [workflow_pack] to .track.toml)"
                    .to_string()
            } else {
                available.join(", ")
            }
        ),
    )
    .with_hint("`track workflow list` shows every template and the query behind it.")
    .into())
}

fn expand_template_query(
    query: &str,
    tmpl: &str,
    project: Option<&str>,
    pack_default: Option<&str>,
    config_default: Option<&str>,
) -> Result<String> {
    if !query.contains("{PROJECT}") {
        return Ok(query.to_string());
    }
    let proj = project.or(pack_default).or(config_default).ok_or_else(|| {
        anyhow!(
            "Project required for template '{}'. Use --project or set default with 'track config project <ID>'",
            tmpl
        )
    })?;
    Ok(query.replace("{PROJECT}", proj))
}

fn handle_delete(client: &dyn IssueTracker, id: &str, format: OutputFormat) -> Result<()> {
    client
        .delete_issue(id)
        .with_context(|| format!("Failed to delete issue '{}'", id))?;

    match format {
        OutputFormat::Json => {
            let response = serde_json::json!({
                "success": true,
                "message": "Issue deleted",
            });
            output_json(&response)?;
        }
        OutputFormat::Text => {
            use colored::Colorize;
            println!("Issue {} deleted successfully", id.cyan().bold());
        }
    }
    Ok(())
}

fn handle_attachments(client: &dyn IssueTracker, id: &str, format: OutputFormat) -> Result<()> {
    let attachments = client
        .list_issue_attachments(id)
        .with_context(|| format!("Failed to list attachments for issue '{}'", id))?;

    output_list(&attachments, format)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn handle_attach(
    client: &dyn IssueTracker,
    id: &str,
    paths: &[std::path::PathBuf],
    name: Option<&str>,
    mime_type: Option<&str>,
    comment: Option<&str>,
    silent: bool,
    format: OutputFormat,
) -> Result<()> {
    let upload = super::attachments::build_attachment_upload(
        paths, name, mime_type, comment, silent, false,
    )?;

    let attachments = client
        .add_issue_attachment(id, &upload)
        .with_context(|| format!("Failed to upload attachment(s) to issue '{}'", id))?;

    output_list(&attachments, format)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn handle_comment(
    client: &dyn IssueTracker,
    id: &str,
    text: &str,
    attach: &[std::path::PathBuf],
    name: Option<&str>,
    mime_type: Option<&str>,
    silent: bool,
    format: OutputFormat,
) -> Result<()> {
    let comment = if attach.is_empty() {
        client
            .add_comment(id, text)
            .with_context(|| format!("Failed to add comment to issue '{}'", id))?
    } else {
        if !client.supports_issue_comment_attachments() {
            return Err(anyhow!(
                "Issue comment attachment upload is not supported by this backend"
            ));
        }

        let upload = super::attachments::build_attachment_upload(
            attach, name, mime_type, None, silent, false,
        )?;

        client
            .add_issue_comment_attachment(id, text, &upload)
            .with_context(|| format!("Failed to add comment attachment(s) to issue '{}'", id))?
    };

    match format {
        OutputFormat::Json => {
            output_json(&comment)?;
        }
        // The agent wrote the text; it does not need it read back.
        OutputFormat::Text if is_agent() => {
            println!("comment added to {id}");
        }
        OutputFormat::Text => {
            use colored::Colorize;
            println!("Comment added to {}:", id.cyan().bold());
            println!("  {}", text);
        }
    }
    Ok(())
}

fn handle_comments(
    client: &dyn IssueTracker,
    id: &str,
    limit: usize,
    all: bool,
    format: OutputFormat,
) -> Result<()> {
    let (comments, fetched) = if all {
        let res = fetch_capped(get_max_results(), |max| client.get_all_comments(id, max))
            .with_context(|| format!("Failed to get comments for issue '{}'", id))?;
        let fetched = Fetched::from_all(Some(&res));
        (res.items, fetched)
    } else {
        let comments = client
            .get_comments_page(id, limit, 0)
            .with_context(|| format!("Failed to get comments for issue '{}'", id))?;
        (comments, Fetched::Page)
    };

    match format {
        OutputFormat::Json => {
            output_json(&comments)?;
        }
        OutputFormat::Text if is_agent() => {
            // A full page may not be the whole thread.
            let more = if !all && limit > 0 && comments.len() >= limit {
                format!("; more may exist: track i comments {id} --all")
            } else {
                String::new()
            };
            println!("comments on {id} ({}{more}):", comments.len());
            for comment in &comments {
                println!("{}", comment.display_agent());
            }
        }
        OutputFormat::Text => {
            use colored::Colorize;
            if comments.is_empty() {
                println!("No comments on {}", id.cyan().bold());
            } else {
                println!("Comments on {} ({}):", id.cyan().bold(), comments.len());
                for comment in &comments {
                    let author = comment
                        .author
                        .as_ref()
                        .map(|a| a.login.as_str())
                        .unwrap_or("unknown");
                    let date = comment
                        .created
                        .map(|d| d.format("%Y-%m-%d %H:%M").to_string())
                        .unwrap_or_default();
                    println!("\n  [{}] {} wrote:", date.dimmed(), author.cyan());
                    for line in comment.text.lines() {
                        println!("    {}", line);
                    }
                }
            }
        }
    }
    output_cap_notice(comments.len(), fetched);
    Ok(())
}

fn handle_history(
    client: &dyn IssueTracker,
    id: &str,
    field: Option<&str>,
    since: Option<&str>,
    format: OutputFormat,
) -> Result<()> {
    let mut events = client
        .get_issue_history(id)
        .with_context(|| format!("Failed to get history for issue '{}'", id))?;

    if let Some(field) = field {
        let wanted = canonical_field_name(field);
        events.retain(|e| unicode_eq_ignore_case(&canonical_field_name(&e.field), &wanted));
    }

    if let Some(since) = since {
        let window = parse_since(since)?;
        let cutoff = chrono::Utc::now() - window;
        events.retain(|e| e.at >= cutoff);
    }

    match format {
        OutputFormat::Json => {
            let payload = serde_json::json!({
                "issue": id,
                "changes": events,
            });
            output_json(&payload)?;
        }
        OutputFormat::Text => {
            use colored::Colorize;
            if events.is_empty() {
                println!("No change history for {}", id.cyan().bold());
            } else {
                println!("History for {} ({}):", id.cyan().bold(), events.len());
                for event in &events {
                    println!("  {}", event.display());
                }
            }
        }
    }
    Ok(())
}

/// Parse a relative duration like `1d`, `24h`, `2w`, `30m`, or `45s` into a
/// [`chrono::Duration`]. Accepts a single integer followed by one unit suffix
/// (`s`, `m`, `h`, `d`, `w`).
fn parse_since(input: &str) -> Result<chrono::Duration> {
    let s = input.trim();
    let split = s
        .find(|c: char| !c.is_ascii_digit())
        .ok_or_else(|| anyhow!("--since '{}' must include a unit (s, m, h, d, or w)", input))?;
    let (num, unit) = s.split_at(split);
    let value: i64 = num
        .parse()
        .map_err(|_| anyhow!("--since '{}' must start with a whole number", input))?;
    if value < 0 {
        return Err(anyhow!("--since '{}' must not be negative", input));
    }
    // Use the checked constructors: the panicking `Duration::weeks` etc. would
    // abort the CLI on an out-of-range value like `9999999999999w`.
    let duration = match unit.trim() {
        "s" => chrono::Duration::try_seconds(value),
        "m" => chrono::Duration::try_minutes(value),
        "h" => chrono::Duration::try_hours(value),
        "d" => chrono::Duration::try_days(value),
        "w" => chrono::Duration::try_weeks(value),
        other => {
            return Err(anyhow!(
                "--since '{}' has an unknown unit '{}'; use s, m, h, d, or w",
                input,
                other
            ));
        }
    };
    duration.ok_or_else(|| anyhow!("--since '{}' is out of range", input))
}

fn handle_link(
    client: &dyn IssueTracker,
    source: &str,
    target: &str,
    link_type: &str,
    format: OutputFormat,
) -> Result<()> {
    let description = link_issues_with_type(client, source, target, link_type)?;

    match format {
        OutputFormat::Json => {
            output_json(&serde_json::json!({
                "success": true,
                "source": source,
                "target": target,
                "linkType": link_type,
                "description": description,
            }))?;
        }
        OutputFormat::Text => {
            use colored::Colorize;
            println!(
                "{} {} {}",
                source.cyan().bold(),
                description.dimmed(),
                target.cyan().bold()
            );
        }
    }
    Ok(())
}

/// Link `source` to `target` and return the relation as read from `source`,
/// e.g. "depends on". `link_type` is a canonical type (relates, depends,
/// subtask, ...) or a backend-native link type name.
pub(crate) fn link_issues_with_type(
    client: &dyn IssueTracker,
    source: &str,
    target: &str,
    link_type: &str,
) -> Result<String> {
    let lowered = link_type.to_lowercase();

    // Parent-child relationships use link_subtask() — each backend implements this natively.
    match lowered.as_str() {
        "subtask" | "subtask-of" => {
            client
                .link_subtask(source, target)
                .with_context(|| format!("Failed to set {} as subtask of {}", source, target))?;
            return Ok("is subtask of".to_string());
        }
        "parent" | "parent-of" => {
            client
                .link_subtask(target, source)
                .with_context(|| format!("Failed to set {} as parent of {}", source, target))?;
            return Ok("is parent of".to_string());
        }
        _ => {}
    }

    // All other link types use link_issues().
    let (canonical_type, direction, description) = match lowered.as_str() {
        "relates" => ("relates", "BOTH", "relates to"),
        "depends" => ("depends", "OUTWARD", "depends on"),
        "required" | "required-for" => ("required", "INWARD", "is required for"),
        "duplicates" | "duplicate" => ("duplicates", "OUTWARD", "duplicates"),
        "duplicated-by" => ("duplicated-by", "INWARD", "is duplicated by"),
        // Pass unrecognized types through to the backend lowercased (bidirectional
        // default). This supports custom link types defined by backend admins,
        // either directly by native name or via link_mappings config.
        other => (other, "BOTH", other),
    };

    client
        .link_issues(source, target, canonical_type, direction)
        .with_context(|| format!("Failed to link {} to {}", source, target))?;

    Ok(description.to_string())
}

fn handle_unlink(
    client: &dyn IssueTracker,
    source: &str,
    link_id: &str,
    format: OutputFormat,
) -> Result<()> {
    client
        .unlink_issues(source, link_id)
        .with_context(|| format!("Failed to unlink {} (link {})", source, link_id))?;

    match format {
        OutputFormat::Json => {
            output_json(&serde_json::json!({
                "success": true,
                "source": source,
                "linkId": link_id,
            }))?;
        }
        OutputFormat::Text => {
            use colored::Colorize;
            println!(
                "{} unlinked (link {} removed)",
                source.cyan().bold(),
                link_id.dimmed()
            );
        }
    }
    Ok(())
}

/// Fallback state field name when no schema information is available.
///
/// Only reached when the project schema can't be fetched or has no state-typed
/// field. All non-YouTrack backends route any State-typed update to their
/// workflow machinery regardless of the name ("State"/"Status"/"Stage" are all
/// accepted), so the fallback only matters for YouTrack, where "State" is the
/// built-in default field name for new projects.
const DEFAULT_STATE_FIELD: &str = "State";

/// Pick the workflow state field from a project schema: the first field whose
/// type contains "state" (case-insensitive), e.g. YouTrack "state[1]".
pub(crate) fn state_field(fields: &[ProjectCustomField]) -> Option<&ProjectCustomField> {
    fields
        .iter()
        .find(|f| f.field_type.to_ascii_lowercase().contains("state"))
}

/// What `issue start` / `issue complete` was asked to move issues to.
#[derive(Debug, Clone, Copy)]
struct StateRequest<'a> {
    state: &'a str,
    /// Given with `--state`, as opposed to the backend's default name.
    explicit: bool,
    /// `issue complete`: a resolved state is wanted.
    completing: bool,
}

/// The state field and value for a transition of `id` when the user did not
/// pass `--field` (issue #308: the field is "State" on some YouTrack
/// projects, "Stage" on others, and a hardcoded name 400s).
///
/// The field name comes from the project schema. When the backend can tell
/// that the requested state does not exist there, the transition fails
/// before any write and names the states that do, except that
/// `issue complete` without `--state` settles on the project's only resolved
/// state. Falls back to [`DEFAULT_STATE_FIELD`] and the requested state when
/// the issue or schema cannot be read or has no state-typed field.
fn resolve_transition(
    lookup: &Lookup,
    id: &str,
    request: StateRequest<'_>,
) -> Result<CustomFieldUpdate> {
    let fallback = || CustomFieldUpdate::State {
        name: DEFAULT_STATE_FIELD.to_string(),
        value: request.state.to_string(),
    };
    let client = lookup.client();
    let pick = |schema: &[ProjectCustomField]| {
        let Some(field) = state_field(schema) else {
            return Ok(fallback());
        };
        pick_state(client, field, request).map(|value| CustomFieldUpdate::State {
            name: field.name.clone(),
            value,
        })
    };

    let Ok(project) = lookup.issue_project(id) else {
        return Ok(fallback());
    };
    let Ok(schema) = lookup.schema(&project.id) else {
        return Ok(fallback());
    };
    let rejection = match pick(&schema) {
        Ok(update) => return Ok(update),
        Err(problem) => invalid_state(problem),
    };

    // A cached schema, or a project read off the issue id, said no. Ask the
    // tracker before believing it.
    let moved = moved_project(lookup, id, &project, &rejection);
    let target = moved.as_ref().unwrap_or(&project);
    if (moved.is_some() || lookup.schema_may_be_stale(&target.id))
        && let Ok(live) = lookup.schema_live(&target.id)
    {
        return pick(&live).map_err(invalid_state);
    }
    Err(rejection)
}

fn invalid_state(problem: FieldProblem) -> anyhow::Error {
    crate::errors::CliError::new(
        crate::errors::CliCode::InvalidState,
        format!("{}. Pass --state <NAME> to choose one.", problem),
    )
    .into()
}

/// The state to send for `request`, or why the backend would refuse it.
fn pick_state(
    client: &dyn IssueTracker,
    field: &ProjectCustomField,
    request: StateRequest<'_>,
) -> std::result::Result<String, FieldProblem> {
    let ValueCheck::Invalid { valid_values } = client.check_field_value(field, request.state)
    else {
        return Ok(request.state.to_string());
    };
    if !request.explicit && request.completing {
        let mut resolved = field.state_values.iter().filter(|state| state.is_resolved);
        if let (Some(only), None) = (resolved.next(), resolved.next()) {
            return Ok(only.name.clone());
        }
    }
    Err(FieldProblem::invalid_value(
        &field.name,
        request.state,
        valid_values,
    ))
}

/// Build the custom field update for a state transition (`issue start`/`issue complete`).
///
/// State-typed field names get the State variant so backends route them to their
/// workflow-transition machinery: "State"/"Stage" (YouTrack), "Status" (Jira).
/// Anything else falls back to SingleEnum.
fn build_state_field_update(field: &str, state: &str) -> CustomFieldUpdate {
    if is_state_field_name(field) {
        CustomFieldUpdate::State {
            name: field.to_string(),
            value: state.to_string(),
        }
    } else {
        CustomFieldUpdate::SingleEnum {
            name: field.to_string(),
            value: state.to_string(),
        }
    }
}

fn handle_state_transition(
    client: &dyn IssueTracker,
    id: &str,
    field_update: CustomFieldUpdate,
    action: &str,
    format: OutputFormat,
) -> Result<()> {
    let state = field_update.values().join(", ");
    let state = state.as_str();
    let update = UpdateIssue {
        custom_fields: vec![field_update],
        ..Default::default()
    };

    let issue = client
        .update_issue(id, &update)
        .with_context(|| format!("Failed to update issue '{}' state to '{}'", id, state))?;

    let warnings = verify_issue_update(&update, &issue);
    crate::output::output_verification_warnings(&warnings, format);

    match format {
        OutputFormat::Json => {
            // `state` is what was asked for. `actual_state` is what the
            // tracker reports afterwards, and `verified` says whether the
            // two agree, so success here cannot hide a transition the
            // tracker ignored.
            output_json(&serde_json::json!({
                "success": true,
                "id": issue.id,
                "id_readable": issue.id_readable,
                "action": action,
                "state": state,
                "actual_state": issue.common_fields().state,
                "verified": warnings.is_empty(),
                "warnings": warnings,
            }))?;
        }
        OutputFormat::Text => {
            use colored::Colorize;
            println!(
                "{} {} ({}={})",
                issue.id_readable.cyan().bold(),
                action.green(),
                update.custom_fields[0].name().dimmed(),
                state.green()
            );
        }
    }
    Ok(())
}

// ============================================================================
// Batch Operations
// ============================================================================

/// Result of a batch operation on a single issue
#[derive(Clone, serde::Serialize)]
struct BatchResult<'a> {
    id: &'a str,
    success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    /// Stable code of the failure (see `track --help` on error codes)
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    id_readable: Option<Cow<'a, str>>,
}

impl<'a> BatchResult<'a> {
    /// Record one issue's outcome. On success, `id_readable` (when known) is
    /// shown in place of `id`.
    fn new(id: &'a str, outcome: Result<Option<Cow<'a, str>>>) -> Self {
        match outcome {
            Ok(id_readable) => Self {
                id,
                success: true,
                error: None,
                code: None,
                id_readable,
            },
            // `{:#}` keeps the cause chain: a context such as "Failed to update
            // issue 'X'" alone would not say why the issue failed.
            Err(e) => Self {
                id,
                success: false,
                error: Some(format!("{:#}", e)),
                code: Some(crate::errors::code_of(&e)),
                id_readable: None,
            },
        }
    }
}

/// Summary of a batch operation
#[derive(serde::Serialize)]
struct BatchSummary<'a> {
    total: usize,
    succeeded: usize,
    failed: usize,
    results: &'a [BatchResult<'a>],
}

fn handle_update_batch(
    lookup: &Lookup,
    ids: &[String],
    args: &IssueFieldArgs,
    format: OutputFormat,
    verbose: bool,
) -> Result<()> {
    let ids = batch_issue_ids(ids)?;
    // Single issue - delegate to original handler
    if let [id] = ids[..] {
        return handle_update(lookup, id, args, format, verbose);
    }

    let results: Vec<BatchResult> = ids
        .iter()
        .map(|&id| {
            let outcome = if args.dry_run {
                build_checked_update(lookup, id, args, None).map(|_| None)
            } else {
                handle_update_single(lookup, id, args, format)
                    .map(|issue| Some(Cow::Owned(issue.id_readable)))
            };
            BatchResult::new(id, outcome)
        })
        .collect();

    let action = if args.dry_run { "validated" } else { "updated" };
    output_batch_results(&results, action, format)
}

/// Internal update function that returns the issue instead of printing
fn handle_update_single(
    lookup: &Lookup,
    id: &str,
    args: &IssueFieldArgs,
    format: OutputFormat,
) -> Result<Issue> {
    let (update, issue) = send_update(lookup, id, args)?;

    let warnings = prefix_warnings(id, verify_issue_update(&update, &issue));
    crate::output::output_verification_warnings(&warnings, format);

    Ok(issue)
}

/// Prefix verification warnings with the issue ID so batch output stays attributable.
fn prefix_warnings(id: &str, warnings: Vec<String>) -> Vec<String> {
    warnings
        .into_iter()
        .map(|w| format!("{}: {}", id, w))
        .collect()
}

/// Trimmed, non-empty IDs from a comma-separated ID list, so a trailing comma
/// or a space after a comma does not become an issue ID. Errors when no ID is
/// left, since an empty batch would report success without touching anything.
fn batch_issue_ids(ids: &[String]) -> Result<Vec<&str>> {
    let ids: Vec<&str> = ids
        .iter()
        .map(|id| id.trim())
        .filter(|id| !id.is_empty())
        .collect();
    if ids.is_empty() {
        return Err(anyhow!("At least one issue ID is required"));
    }
    Ok(ids)
}

fn handle_delete_batch(
    client: &dyn IssueTracker,
    ids: &[String],
    format: OutputFormat,
) -> Result<()> {
    let ids = batch_issue_ids(ids)?;
    // Single issue - delegate to original handler
    if let [id] = ids[..] {
        return handle_delete(client, id, format);
    }

    let results: Vec<BatchResult> = ids
        .iter()
        .map(|&id| {
            let outcome = client
                .delete_issue(id)
                .map(|()| Some(Cow::Borrowed(id)))
                .map_err(anyhow::Error::from);
            BatchResult::new(id, outcome)
        })
        .collect();

    output_batch_results(&results, "deleted", format)
}

fn handle_state_transition_batch(
    lookup: &Lookup,
    ids: &[String],
    field: Option<&str>,
    request: StateRequest<'_>,
    action: &str,
    format: OutputFormat,
) -> Result<()> {
    let client = lookup.client();
    let ids = batch_issue_ids(ids)?;
    // Explicit --field wins and involves no lookup; otherwise the state field
    // comes from each issue's project schema, which is read once per project.
    // Auto-resolved fields are state-typed by construction, so they always
    // get the State variant (routing YouTrack to its commands API) even under
    // exotic names.
    let update_for = |id: &str| match field {
        Some(f) => Ok(build_state_field_update(f, request.state)),
        None => resolve_transition(lookup, id, request),
    };

    // Single issue - delegate to original handler
    if let [id] = ids[..] {
        let field_update = update_for(id)?;
        return handle_state_transition(client, id, field_update, action, format);
    }

    let results: Vec<BatchResult> = ids
        .iter()
        .map(|&id| {
            let outcome = update_for(id).and_then(|field_update| {
                let update = UpdateIssue {
                    custom_fields: vec![field_update],
                    ..Default::default()
                };
                let issue = client.update_issue(id, &update)?;
                let warnings = prefix_warnings(id, verify_issue_update(&update, &issue));
                crate::output::output_verification_warnings(&warnings, format);
                Ok(Some(Cow::Owned(issue.id_readable)))
            });
            BatchResult::new(id, outcome)
        })
        .collect();

    output_batch_results(&results, action, format)
}

/// Print the batch report, then fail if any issue failed so the exit code
/// reflects partial failure as it does for a single issue.
fn output_batch_results(results: &[BatchResult], action: &str, format: OutputFormat) -> Result<()> {
    let succeeded = results.iter().filter(|r| r.success).count();
    let failed = results.len() - succeeded;

    let summary = BatchSummary {
        total: results.len(),
        succeeded,
        failed,
        results,
    };

    match format {
        OutputFormat::Json => {
            output_json(&summary)?;
        }
        OutputFormat::Text if is_agent() => {
            println!("{succeeded} of {} {action}", results.len());
            for result in results {
                let id = result.id_readable.as_deref().unwrap_or(result.id);
                match &result.error {
                    None => println!("ok {id}"),
                    Some(error) => println!("failed {id}: {error}"),
                }
            }
        }
        OutputFormat::Text => {
            use colored::Colorize;

            // Print summary line
            if failed == 0 {
                println!(
                    "{} {} issues {}",
                    "✓".green().bold(),
                    succeeded,
                    action.green()
                );
            } else {
                println!(
                    "{} {}/{} issues {} ({} failed)",
                    if succeeded > 0 {
                        "⚠".yellow()
                    } else {
                        "✗".red()
                    },
                    succeeded,
                    results.len(),
                    action,
                    failed
                );
            }

            // Print individual results
            for result in results {
                let id = result.id_readable.as_deref().unwrap_or(result.id);
                if result.success {
                    println!("  {} {}", "✓".green(), id.cyan());
                } else {
                    let error = result.error.as_deref().unwrap_or("Unknown error");
                    println!("  {} {} - {}", "✗".red(), id.cyan(), error.red());
                }
            }
        }
    }

    if failed > 0 {
        return Err(crate::errors::CliError::new(
            crate::errors::CliCode::PartialFailure,
            format!("{} of {} issues were not {}", failed, results.len(), action),
        )
        .with_hint(
            "The per-issue results above say which failed and why; rerun with only those ids.",
        )
        .into());
    }
    Ok(())
}

/// Verify that an issue update was correctly applied by the backend.
/// Returns a list of warning messages for fields that do not match the request.
pub(crate) fn verify_issue_update(requested: &UpdateIssue, result: &Issue) -> Vec<String> {
    let mut warnings = Vec::new();

    if let Some(req_summary) = &requested.summary
        && result.summary != *req_summary
    {
        warnings.push(format!(
            "Summary: expected '{}', got '{}'",
            req_summary, result.summary
        ));
    }

    if let Some(req_desc) = &requested.description
        && result.description.as_deref() != Some(req_desc)
    {
        warnings.push("Description: update was not applied correctly".to_string());
    }

    for req_field in &requested.custom_fields {
        if let Some(warning) = verify_field_match(req_field, &result.custom_fields) {
            warnings.push(warning);
        }
    }

    warnings
}

/// Verify that an issue creation correctly applied all requested fields.
pub(crate) fn verify_issue_create(requested: &CreateIssue, result: &Issue) -> Vec<String> {
    let mut warnings = Vec::new();

    if result.summary != requested.summary {
        warnings.push(format!(
            "Summary: expected '{}', got '{}'",
            requested.summary, result.summary
        ));
    }

    if let Some(req_desc) = &requested.description
        && result.description.as_deref() != Some(req_desc)
    {
        warnings.push("Description: was not saved correctly".to_string());
    }

    for req_field in &requested.custom_fields {
        if let Some(warning) = verify_field_match(req_field, &result.custom_fields) {
            warnings.push(warning);
        }
    }

    warnings
}

/// Helper to verify if a requested custom field update is reflected in the issue's custom fields.
fn verify_field_match(
    requested: &CustomFieldUpdate,
    actual_fields: &[tracker_core::CustomField],
) -> Option<String> {
    use tracker_core::CustomField;

    let req_name = requested.name();

    let actual = actual_fields
        .iter()
        .find(|f| unicode_eq_ignore_case(f.name(), req_name));

    // A State update targets the tracker's workflow state field whatever the backend
    // names it (YouTrack "State"/"Stage", Jira "Status"). When the requested name has
    // no match, fall back to the result's State-typed field — but only when there is
    // exactly one, so we never verify against the wrong field.
    let actual = actual.or_else(|| {
        if !matches!(requested, CustomFieldUpdate::State { .. }) {
            return None;
        }
        let mut states = actual_fields
            .iter()
            .filter(|f| matches!(f, CustomField::State { .. }));
        let first = states.next();
        if states.next().is_none() { first } else { None }
    });

    match (requested, actual) {
        (
            CustomFieldUpdate::SingleEnum { name, value },
            Some(CustomField::SingleEnum {
                value: actual_val, ..
            }),
        ) => {
            if actual_val.as_deref().unwrap_or("") != value {
                Some(format!(
                    "Field '{}': expected '{}', got '{}'",
                    name,
                    value,
                    actual_val.as_deref().unwrap_or("None")
                ))
            } else {
                None
            }
        }
        (
            CustomFieldUpdate::MultiEnum { name, values },
            Some(CustomField::MultiEnum {
                values: actual_vals,
                ..
            }),
        ) => {
            if actual_vals != values {
                Some(format!(
                    "Field '{}': expected '{}', got '{}'",
                    name,
                    values.join(", "),
                    actual_vals.join(", ")
                ))
            } else {
                None
            }
        }
        (
            CustomFieldUpdate::State { value, .. },
            Some(CustomField::State {
                name: actual_name,
                value: actual_val,
                ..
            }),
        ) => {
            // Every backend matches state names case-insensitively.
            if !unicode_eq_ignore_case(actual_val.as_deref().unwrap_or(""), value) {
                Some(format!(
                    "Field '{}': expected '{}', got '{}'",
                    actual_name,
                    value,
                    actual_val.as_deref().unwrap_or("None")
                ))
            } else {
                None
            }
        }
        (
            CustomFieldUpdate::SingleUser { name, login },
            Some(CustomField::SingleUser {
                login: actual_login,
                ..
            }),
        ) => {
            if actual_login.as_deref().unwrap_or("") != login {
                Some(format!(
                    "Field '{}': expected user '{}', got '{}'",
                    name,
                    login,
                    actual_login.as_deref().unwrap_or("None")
                ))
            } else {
                None
            }
        }
        (
            CustomFieldUpdate::MultiEnum { name, values },
            Some(CustomField::SingleEnum {
                value: actual_val, ..
            }),
        ) => {
            // Backend might have mapped multi to single if only one value sent
            if values.len() == 1 {
                if actual_val.as_deref().unwrap_or("") != values[0] {
                    Some(format!(
                        "Field '{}': expected '{}', got '{}'",
                        name,
                        values[0],
                        actual_val.as_deref().unwrap_or("None")
                    ))
                } else {
                    None
                }
            } else {
                // For true multi-enum, we'd need a MultiEnum variant in CustomField (which tracker-core currently lacks, it usually flattens)
                None
            }
        }
        (_, None) => Some(format!(
            "Field '{}': update was ignored by the server",
            req_name
        )),
        _ => None, // Type mismatch or other case — already handled by build_custom_fields or server
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rules with no aliases: field names are matched as written.
    static AS_WRITTEN: ValidationRules = ValidationRules {
        names_exhaustive: false,
        name_aliases: &[],
        read_only_fields: &[],
    };

    fn as_written(schema: &[ProjectCustomField]) -> Option<FieldTypes<'_>> {
        Some(FieldTypes {
            rules: &AS_WRITTEN,
            schema,
        })
    }

    #[test]
    fn parses_field_value_correctly() {
        let (name, value) = parse_field_value("Priority=Major").unwrap();
        assert_eq!(name, "Priority");
        assert_eq!(value, "Major");
    }

    #[test]
    fn parses_field_value_with_equals_in_value() {
        let (name, value) = parse_field_value("Formula=a=b+c").unwrap();
        assert_eq!(name, "Formula");
        assert_eq!(value, "a=b+c");
    }

    #[test]
    fn rejects_field_value_without_equals() {
        assert!(parse_field_value("InvalidFormat").is_err());
    }

    #[test]
    fn rejects_field_value_with_empty_name() {
        assert!(parse_field_value("=Value").is_err());
    }

    #[test]
    fn rejects_field_value_with_empty_value() {
        assert!(parse_field_value("Name=").is_err());
    }

    #[test]
    fn batch_issue_ids_trims_and_drops_blank_entries() {
        let ids = ["A-1".to_string(), " B-2 ".to_string(), String::new()];
        assert_eq!(batch_issue_ids(&ids).unwrap(), vec!["A-1", "B-2"]);
    }

    #[test]
    fn batch_issue_ids_rejects_an_empty_list() {
        assert!(batch_issue_ids(&[]).is_err());
        assert!(batch_issue_ids(&[" ".to_string()]).is_err());
    }

    #[test]
    fn parse_since_supports_all_units() {
        assert_eq!(parse_since("45s").unwrap(), chrono::Duration::seconds(45));
        assert_eq!(parse_since("30m").unwrap(), chrono::Duration::minutes(30));
        assert_eq!(parse_since("24h").unwrap(), chrono::Duration::hours(24));
        assert_eq!(parse_since("7d").unwrap(), chrono::Duration::days(7));
        assert_eq!(parse_since("2w").unwrap(), chrono::Duration::weeks(2));
        // Surrounding whitespace is tolerated.
        assert_eq!(parse_since(" 1d ").unwrap(), chrono::Duration::days(1));
    }

    #[test]
    fn parse_since_rejects_bad_input() {
        assert!(parse_since("10").is_err()); // missing unit
        assert!(parse_since("d").is_err()); // missing number
        assert!(parse_since("5y").is_err()); // unknown unit
        assert!(parse_since("-1d").is_err()); // negative / non-digit lead
        assert!(parse_since("").is_err()); // empty
    }

    #[test]
    fn parse_since_rejects_overflow_without_panicking() {
        // i64::MAX weeks overflows chrono's internal seconds; must error, not panic.
        let huge = format!("{}w", i64::MAX);
        assert!(parse_since(&huge).is_err());
        // A value too large to fit in i64 at all is also a graceful error.
        assert!(parse_since("99999999999999999999999d").is_err());
    }

    #[test]
    fn builds_custom_fields_from_cli_args() {
        let fields = vec!["Type=Bug".to_string(), "Component=UI".to_string()];
        let result =
            build_custom_fields(&fields, Some("Open"), Some("Major"), Some("john"), None).unwrap();

        assert_eq!(result.len(), 5); // 2 fields + state + priority + assignee
    }

    #[test]
    fn builds_custom_fields_with_type_detection() {
        use tracker_core::ProjectCustomField;

        let schema = vec![
            ProjectCustomField {
                id: "1".to_string(),
                name: "Phase".to_string(),
                field_type: "state[1]".to_string(),
                required: true,
                values: vec!["Planning".to_string(), "Development".to_string()],
                state_values: vec![],
                values_complete: false,
            },
            ProjectCustomField {
                id: "2".to_string(),
                name: "System".to_string(),
                field_type: "enum[1]".to_string(),
                required: true,
                values: vec!["Web".to_string(), "Mobile".to_string()],
                state_values: vec![],
                values_complete: false,
            },
            ProjectCustomField {
                id: "3".to_string(),
                name: "Reviewer".to_string(),
                field_type: "user[1]".to_string(),
                required: false,
                values: vec![],
                state_values: vec![],
                values_complete: false,
            },
            ProjectCustomField {
                id: "4".to_string(),
                name: "Platform".to_string(),
                field_type: "enum[*]".to_string(),
                required: true,
                values: vec![
                    "Windows".to_string(),
                    "macOS".to_string(),
                    "Linux".to_string(),
                ],
                state_values: vec![],
                values_complete: false,
            },
        ];

        let fields = vec![
            "Phase=Planning".to_string(),
            "System=Web".to_string(),
            "Reviewer=alice".to_string(),
            "Platform=Windows, macOS".to_string(),
        ];
        let result = build_custom_fields(&fields, None, None, None, as_written(&schema)).unwrap();

        assert_eq!(result.len(), 4);
        assert!(
            matches!(&result[0], CustomFieldUpdate::State { name, value } if name == "Phase" && value == "Planning"),
            "Phase should be detected as State, got: {:?}",
            result[0]
        );
        assert!(
            matches!(&result[1], CustomFieldUpdate::SingleEnum { name, value } if name == "System" && value == "Web"),
            "System should be detected as SingleEnum, got: {:?}",
            result[1]
        );
        assert!(
            matches!(&result[2], CustomFieldUpdate::SingleUser { name, login } if name == "Reviewer" && login == "alice"),
            "Reviewer should be detected as SingleUser, got: {:?}",
            result[2]
        );
        match &result[3] {
            CustomFieldUpdate::MultiEnum { name, values } => {
                assert_eq!(name, "Platform");
                assert_eq!(values, &["Windows", "macOS"]);
            }
            other => panic!("Platform should be detected as MultiEnum, got: {:?}", other),
        }
    }

    fn schema_field(name: &str, field_type: &str) -> ProjectCustomField {
        ProjectCustomField {
            id: name.to_lowercase(),
            name: name.to_string(),
            field_type: field_type.to_string(),
            required: false,
            values: vec![],
            state_values: vec![],
            values_complete: false,
        }
    }

    #[test]
    fn state_field_finds_state_typed_field_regardless_of_name() {
        // Issue #308: the workflow field may be named "State", "Stage", or
        // anything else - detection must go by field type, not name.
        let schema = vec![
            schema_field("Priority", "enum[1]"),
            schema_field("Stage", "state[1]"),
        ];
        assert_eq!(state_field(&schema).map(|f| f.name.as_str()), Some("Stage"));

        let schema = vec![
            schema_field("Assignee", "user[1]"),
            schema_field("Workflow Step", "state[1]"),
        ];
        assert_eq!(
            state_field(&schema).map(|f| f.name.as_str()),
            Some("Workflow Step")
        );
    }

    #[test]
    fn state_field_matches_field_type_case_insensitively() {
        let schema = vec![schema_field("State", "State[1]")];
        assert_eq!(state_field(&schema).map(|f| f.name.as_str()), Some("State"));
    }

    #[test]
    fn state_field_returns_none_without_state_typed_field() {
        let schema = vec![
            schema_field("Priority", "enum[1]"),
            schema_field("Assignee", "user[1]"),
        ];
        assert_eq!(state_field(&schema).map(|f| f.name.as_str()), None);
        assert!(state_field(&[]).is_none());
    }

    #[test]
    fn state_field_picks_first_of_multiple_state_fields() {
        let schema = vec![
            schema_field("State", "state[1]"),
            schema_field("Stage", "state[1]"),
        ];
        assert_eq!(state_field(&schema).map(|f| f.name.as_str()), Some("State"));
    }

    #[test]
    fn state_transition_update_routes_known_names_to_state_variant() {
        assert!(matches!(
            build_state_field_update("State", "Done"),
            CustomFieldUpdate::State { .. }
        ));
        assert!(matches!(
            build_state_field_update("stage", "Done"),
            CustomFieldUpdate::State { .. }
        ));
        assert!(matches!(
            build_state_field_update("Status", "Done"),
            CustomFieldUpdate::State { .. }
        ));
        assert!(matches!(
            build_state_field_update("Kanban State", "Done"),
            CustomFieldUpdate::SingleEnum { .. }
        ));
    }

    #[test]
    fn resolve_query_returns_direct_query() {
        let result = resolve_search_query(Some("project: PROJ"), None, None, None, None);
        assert!(result.is_ok());
        assert_eq!(result.unwrap(), "project: PROJ");
    }

    #[test]
    fn resolve_query_requires_query_or_template() {
        let result = resolve_search_query(None, None, None, None, None);
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("Either a search query")
        );
    }

    #[test]
    fn resolve_query_uses_pack_template_and_expands_project() {
        let dir = tempfile::TempDir::new().unwrap();
        let pack = dir.path().join("pack.toml");
        std::fs::write(
            &pack,
            r#"
[workflow_pack]
name = "Test pack"

[[workflow_pack.queries]]
name = "ready"
description = "Ready work."
query = "project: {PROJECT} #Unresolved State: {Ready}"
"#,
        )
        .unwrap();

        let result = resolve_search_query(None, Some("ready"), Some("DEMO"), None, Some(&pack));
        assert_eq!(result.unwrap(), "project: DEMO #Unresolved State: {Ready}");
    }

    #[test]
    fn resolve_query_skips_project_when_placeholder_absent() {
        let dir = tempfile::TempDir::new().unwrap();
        let pack = dir.path().join("pack.toml");
        std::fs::write(
            &pack,
            r#"
[workflow_pack]
name = "Test pack"

[[workflow_pack.queries]]
name = "opened"
description = "Open issues."
query = "state=opened"
"#,
        )
        .unwrap();

        let result = resolve_search_query(None, Some("opened"), None, None, Some(&pack));
        assert_eq!(result.unwrap(), "state=opened");
    }

    #[test]
    fn create_payload_deserializes_parent() {
        let json = r#"{"project":"PROJ","summary":"Child","parent":"PROJ-100"}"#;
        let parsed: CreateIssuePayload = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.parent.as_deref(), Some("PROJ-100"));
    }

    #[test]
    fn create_payload_parent_defaults_to_none() {
        let json = r#"{"project":"PROJ","summary":"Regular"}"#;
        let parsed: CreateIssuePayload = serde_json::from_str(json).unwrap();
        assert!(parsed.parent.is_none());
    }

    #[test]
    fn update_payload_deserializes_parent() {
        let json = r#"{"parent":"PROJ-200"}"#;
        let result = parse_update_payload(json);
        assert!(result.is_ok());
        let update = result.unwrap();
        assert_eq!(update.parent.as_deref(), Some("PROJ-200"));
    }

    #[test]
    fn update_payload_parent_alone_is_valid() {
        // parent alone should satisfy the "at least one field" requirement
        let json = r#"{"parent":"PROJ-100"}"#;
        let result = parse_update_payload(json);
        assert!(result.is_ok());
    }

    #[test]
    fn update_payload_empty_still_rejected() {
        let json = r#"{}"#;
        let result = parse_update_payload(json);
        assert!(result.is_err());
    }

    #[test]
    fn build_custom_fields_passes_an_unknown_field_through() {
        use tracker_core::ProjectCustomField;

        let schema = vec![ProjectCustomField {
            id: "1".to_string(),
            name: "Priority".to_string(),
            field_type: "enum[1]".to_string(),
            required: false,
            values: vec![],
            state_values: vec![],
            values_complete: false,
        }];

        // "Story Points" is not in the schema: building is not checking, so
        // it is built as a plain enum and left for validation to judge.
        let fields = vec!["Story Points=5".to_string()];
        let result = build_custom_fields(&fields, None, None, None, as_written(&schema));
        assert!(result.is_ok());
        let updates = result.unwrap();
        assert_eq!(updates.len(), 1);
        assert!(
            matches!(&updates[0], CustomFieldUpdate::SingleEnum { name, value }
                if name == "Story Points" && value == "5"
            ),
        );
    }

    #[test]
    fn build_custom_fields_without_schema_defaults_to_single_enum() {
        let fields = vec!["Story Points=5".to_string(), "State=Done".to_string()];
        let updates = build_custom_fields(&fields, None, None, None, None).unwrap();
        assert!(
            updates
                .iter()
                .all(|update| matches!(update, CustomFieldUpdate::SingleEnum { .. })),
            "{updates:?}"
        );
    }

    #[test]
    fn verifies_issue_update_success() {
        use tracker_core::{CustomField, ProjectRef};

        let requested = UpdateIssue {
            summary: Some("New Title".to_string()),
            custom_fields: vec![CustomFieldUpdate::State {
                name: "State".to_string(),
                value: "Done".to_string(),
            }],
            ..Default::default()
        };

        let result = Issue {
            id: "1".into(),
            id_readable: "PROJ-1".into(),
            summary: "New Title".into(),
            description: None,
            project: ProjectRef {
                id: "P".into(),
                name: None,
                short_name: None,
            },
            custom_fields: vec![CustomField::State {
                name: "State".to_string(),
                value: Some("Done".to_string()),
                is_resolved: true,
            }],
            tags: vec![],
            created: chrono::Utc::now(),
            updated: chrono::Utc::now(),
            resolved: None,
        };

        let warnings = verify_issue_update(&requested, &result);
        assert!(warnings.is_empty());
    }

    #[test]
    fn detects_verification_mismatch() {
        use tracker_core::{CustomField, ProjectRef};

        let requested = UpdateIssue {
            summary: Some("New Title".to_string()),
            custom_fields: vec![CustomFieldUpdate::State {
                name: "State".to_string(),
                value: "Done".to_string(),
            }],
            ..Default::default()
        };

        // Result still has old summary and state
        let result = Issue {
            id: "1".into(),
            id_readable: "PROJ-1".into(),
            summary: "Old Title".into(),
            description: None,
            project: ProjectRef {
                id: "P".into(),
                name: None,
                short_name: None,
            },
            custom_fields: vec![CustomField::State {
                name: "State".to_string(),
                value: Some("Open".to_string()),
                is_resolved: false,
            }],
            tags: vec![],
            created: chrono::Utc::now(),
            updated: chrono::Utc::now(),
            resolved: None,
        };

        let warnings = verify_issue_update(&requested, &result);
        assert_eq!(warnings.len(), 2);
        assert!(warnings[0].contains("Summary"));
        assert!(warnings[1].contains("State"));
    }

    #[test]
    fn state_field_update_routes_status_state_and_stage_to_state_variant() {
        for field in ["Status", "status", "State", "Stage", "STAGE"] {
            assert!(
                matches!(
                    build_state_field_update(field, "Done"),
                    CustomFieldUpdate::State { .. }
                ),
                "'{}' should build a State update",
                field
            );
        }
        assert!(matches!(
            build_state_field_update("Backlog", "Done"),
            CustomFieldUpdate::SingleEnum { .. }
        ));
    }

    #[test]
    fn verifies_state_update_against_renamed_state_field() {
        use tracker_core::CustomField;

        // Jira: the CLI requests "State", the converted issue names the field "Status"
        let requested = CustomFieldUpdate::State {
            name: "State".to_string(),
            value: "Done".to_string(),
        };
        let actual = vec![CustomField::State {
            name: "Status".to_string(),
            value: Some("Done".to_string()),
            is_resolved: true,
        }];

        assert!(verify_field_match(&requested, &actual).is_none());
    }

    #[test]
    fn detects_state_mismatch_against_renamed_state_field() {
        use tracker_core::CustomField;

        let requested = CustomFieldUpdate::State {
            name: "State".to_string(),
            value: "Done".to_string(),
        };
        let actual = vec![CustomField::State {
            name: "Status".to_string(),
            value: Some("New".to_string()),
            is_resolved: false,
        }];

        let warning = verify_field_match(&requested, &actual).expect("mismatch must warn");
        assert!(
            warning.contains("Status"),
            "warning should name the actual field: {}",
            warning
        );
        assert!(warning.contains("Done") && warning.contains("New"));
    }

    #[test]
    fn state_fallback_requires_unique_state_field() {
        use tracker_core::CustomField;

        let requested = CustomFieldUpdate::State {
            name: "Phase".to_string(),
            value: "Done".to_string(),
        };
        let actual = vec![
            CustomField::State {
                name: "State".to_string(),
                value: Some("Done".to_string()),
                is_resolved: true,
            },
            CustomField::State {
                name: "Stage".to_string(),
                value: Some("Develop".to_string()),
                is_resolved: false,
            },
        ];

        // Two state fields and no name match: never guess, report as ignored
        let warning = verify_field_match(&requested, &actual).expect("ambiguity must warn");
        assert!(warning.contains("ignored"));
    }

    #[test]
    fn non_state_updates_do_not_fall_back_to_state_field() {
        use tracker_core::CustomField;

        let requested = CustomFieldUpdate::SingleEnum {
            name: "Component".to_string(),
            value: "UI".to_string(),
        };
        let actual = vec![CustomField::State {
            name: "Status".to_string(),
            value: Some("Done".to_string()),
            is_resolved: true,
        }];

        let warning = verify_field_match(&requested, &actual).expect("missing field must warn");
        assert!(warning.contains("ignored"));
    }

    // ---- Validation against the backends' own rules (no requests) ----

    fn github() -> github_backend::GitHubClient {
        github_backend::GitHubClient::new("owner", "repo", "token")
    }

    /// GitHub's built-in schema: Status, Assignee, Labels, Milestone.
    fn github_schema() -> Vec<ProjectCustomField> {
        github().get_project_custom_fields("").unwrap()
    }

    fn jira() -> jira_backend::JiraClient {
        jira_backend::JiraClient::new("http://127.0.0.1:1", "me@example.com", "token")
    }

    fn jira_schema() -> Vec<ProjectCustomField> {
        let mut status = schema_field("Status", "state[1]");
        status.values = vec!["To Do".into(), "In Progress".into(), "Done".into()];
        status.values_complete = true;
        let mut priority = schema_field("Priority", "enum[1]");
        // Not read from the instance, so Jira itself does not judge values.
        priority.values = vec!["High".into(), "Low".into()];
        vec![status, priority]
    }

    fn enum_update(name: &str, value: &str) -> CustomFieldUpdate {
        CustomFieldUpdate::SingleEnum {
            name: name.to_string(),
            value: value.to_string(),
        }
    }

    /// What `--state` sends.
    fn state_shorthand(value: &str) -> CustomFieldUpdate {
        shorthand_field_updates(Some(value), None, None)
            .next()
            .unwrap()
    }

    #[test]
    fn strict_mode_keeps_the_backends_aliases_and_value_mappings() {
        // `--state done --validate` on GitHub: State is Status there, and
        // `done` is how the write path spells `closed`.
        let report = evaluate_fields(
            &github(),
            &github_schema(),
            &[state_shorthand("done")],
            ValidationMode::Strict,
        );
        assert_eq!(report, ValidationReport::default());

        // `--state Done --validate` on Jira used to be "Unknown field 'State'".
        let report = evaluate_fields(
            &jira(),
            &jira_schema(),
            &[state_shorthand("Done")],
            ValidationMode::Strict,
        );
        assert_eq!(report, ValidationReport::default());
    }

    #[test]
    fn strict_mode_refuses_whatever_the_default_refuses() {
        // GitHub drops Labels set as a field: an error in Default, so in
        // Strict too (it used to pass Strict and be dropped).
        for mode in [ValidationMode::Default, ValidationMode::Strict] {
            let report = evaluate_fields(
                &github(),
                &github_schema(),
                &[enum_update("Labels", "bug")],
                mode,
            );
            assert!(
                matches!(&report.errors[..], [FieldProblem::ReadOnlyField { name, .. }] if name == "Labels"),
                "{mode:?}: {report:?}"
            );
        }
    }

    #[test]
    fn strict_mode_adds_only_unknown_names_and_listed_values() {
        // Jira lets unlisted fields through and does not judge a value list
        // it did not read from the instance. Strict refuses both.
        let updates = [
            enum_update("Sprint", "12"),
            enum_update("Priority", "Urgent"),
        ];
        let default = evaluate_fields(&jira(), &jira_schema(), &updates, ValidationMode::Default);
        assert!(default.errors.is_empty(), "{default:?}");
        assert_eq!(
            default.warnings,
            [FieldProblem::unknown_field("Sprint", &jira_schema())]
        );

        let strict = evaluate_fields(&jira(), &jira_schema(), &updates, ValidationMode::Strict);
        assert_eq!(
            strict.errors,
            [
                FieldProblem::unknown_field("Sprint", &jira_schema()),
                FieldProblem::invalid_value(
                    "Priority",
                    "Urgent",
                    vec!["High".into(), "Low".into()]
                ),
            ]
        );
        assert!(strict.warnings.is_empty());
    }

    #[test]
    fn off_mode_only_names_fields_the_schema_lacks() {
        let schema = github_schema();
        let updates = [
            enum_update("Labels", "bug"),
            state_shorthand("nonsense"),
            enum_update("Sprint", "1"),
        ];
        let report = evaluate_fields(&github(), &schema, &updates, ValidationMode::Off);
        assert_eq!(
            report,
            ValidationReport {
                errors: vec![],
                warnings: vec![FieldProblem::unknown_field("Sprint", &schema)],
            }
        );
    }

    #[test]
    fn a_name_a_lenient_schema_cannot_place_is_not_worth_a_refetch() {
        let unknown = ValidationReport {
            errors: vec![],
            warnings: vec![FieldProblem::unknown_field("Due date", &jira_schema())],
        };
        // Jira takes fields its schema does not list: a refetch would not
        // place the name either.
        assert!(!worth_a_live_schema(&jira().validation_rules(), &unknown));
        // GitHub lists everything, so the name may be new since caching.
        assert!(worth_a_live_schema(&github().validation_rules(), &unknown));
        // A rejection always is.
        let rejected = ValidationReport {
            errors: unknown.warnings.clone(),
            warnings: vec![],
        };
        assert!(worth_a_live_schema(&jira().validation_rules(), &rejected));
    }

    #[test]
    fn field_types_follow_the_backends_aliases() {
        // `--field State=closed` on GitHub sets Status, a state field.
        let rules = github().validation_rules();
        let schema = github_schema();
        let types = Some(FieldTypes {
            rules: &rules,
            schema: &schema,
        });
        let updates =
            build_custom_fields(&["State=closed".to_string()], None, None, None, types).unwrap();
        assert!(
            matches!(&updates[..], [CustomFieldUpdate::State { name, value }] if name == "State" && value == "closed"),
            "{updates:?}"
        );

        // Linear's `Tags` is its multi-valued Labels, so a list is split.
        let rules = linear_backend::LinearClient::new("token").validation_rules();
        let schema = vec![schema_field("Labels", "enum[*]")];
        let types = Some(FieldTypes {
            rules: &rules,
            schema: &schema,
        });
        let updates =
            build_custom_fields(&["Tags=bug, ui".to_string()], None, None, None, types).unwrap();
        assert!(
            matches!(&updates[..], [CustomFieldUpdate::MultiEnum { name, values }] if name == "Tags" && values == &["bug", "ui"]),
            "{updates:?}"
        );
    }

    #[test]
    fn an_update_is_built_and_checked_with_the_backends_rules() {
        // The whole path, on GitHub, whose schema costs no request.
        let client = github();
        let lookup = Lookup::new(&client, false);
        let strict = FieldCheck::new(ValidationMode::Strict, true, false);
        let build = |fields: &'static [&'static str]| {
            move |types: Option<FieldTypes>| {
                let fields: Vec<String> = fields.iter().map(|f| f.to_string()).collect();
                build_custom_fields(&fields, None, None, None, types)
            }
        };

        let (updates, _) =
            build_issue_fields(&lookup, "42", None, strict, build(&["State=done"])).unwrap();
        assert!(matches!(&updates[..], [CustomFieldUpdate::State { .. }]));

        let err =
            build_issue_fields(&lookup, "42", None, strict, build(&["Labels=bug"])).unwrap_err();
        assert_eq!(crate::errors::code_of(&err), "read_only_field", "{err:#}");
    }
}
