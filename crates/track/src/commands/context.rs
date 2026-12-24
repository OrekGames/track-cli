//! `track context` handler over `ContextPackService`.

use anyhow::Result;
use colored::Colorize;

use crate::app::{AppContext, ContextOpts, PrimeOpts};
use crate::cli::ContextArgs;
use crate::output::{AGENT_ITEM_HEADER, Presenter, agent_item_row};

pub fn handle_context(
    ctx: &AppContext<'_>,
    args: &ContextArgs,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let opts = ContextOpts {
        project: args.project.clone(),
        refresh: args.refresh,
        include_issues: args.include_issues,
        issue_limit: args.issue_limit,
    };
    let pack = ctx.context_pack().build_aggregated_context(&opts)?;

    if presenter.is_json() {
        return presenter.render_json(&pack);
    }

    if presenter.is_agent() {
        let prime = ctx.context_pack().build_prime(&PrimeOpts {
            project: args.project.clone(),
            max_values: crate::cli::DEFAULT_PRIME_MAX_VALUES,
        });
        let mut out = super::prime::render_prime_text(&prime);
        if let Some(items) = &pack.items {
            out.push_str(&format!(
                "unresolved items ({}):\n{AGENT_ITEM_HEADER}\n",
                items.len()
            ));
            for item in items {
                out.push_str(&agent_item_row(item));
                out.push('\n');
            }
        }
        return presenter.render_text(&out);
    }

    let mut out = format!(
        "{}:\n  {}: {}\n  {}: {} ({})\n",
        "AI Context".white().bold(),
        "Generated".dimmed(),
        pack.generated_at.to_rfc3339(),
        "Backend".dimmed(),
        pack.backend.cyan(),
        pack.base_url.dimmed(),
    );
    if pack.stale {
        out.push_str(&format!(
            "  {}: {}\n",
            "Cache".dimmed(),
            "stale (run 'track cache refresh' or 'track context --refresh')".yellow()
        ));
    }
    if let Some(user) = &pack.current_user {
        out.push_str(&format!("  {}: {}\n", "You".dimmed(), user.handle.cyan()));
    }
    if let Some(default_proj) = &pack.default_project {
        out.push_str(&format!(
            "  {}: {}\n",
            "Default project".dimmed(),
            default_proj.cyan().bold()
        ));
    }

    out.push_str(&format!("\n{}:\n", "Projects".white().bold()));
    for p in &pack.projects {
        out.push_str(&format!("  {} - {}\n", p.key.cyan().bold(), p.name));
    }

    if !pack.schemas.is_empty() {
        out.push_str(&format!("\n{}:\n", "Schemas".white().bold()));
        for (key, schema) in &pack.schemas {
            let states: Vec<&str> = schema.states.iter().map(|s| s.name.as_str()).collect();
            out.push_str(&format!(
                "  {}: states [{}], {} fields\n",
                key.cyan(),
                states.join(", "),
                schema.fields.len()
            ));
        }
    }

    if !pack.query_templates.is_empty() {
        out.push_str(&format!("\n{}:\n", "Query Templates".white().bold()));
        for qt in &pack.query_templates {
            out.push_str(&format!(
                "  {}: {}\n",
                qt.name.cyan(),
                qt.description.dimmed()
            ));
        }
    }

    if !pack.recent_items.is_empty() {
        out.push_str(&format!("\n{}:\n", "Recent Items".white().bold()));
        for ri in pack.recent_items.iter().take(10) {
            out.push_str(&format!(
                "  {} [{}] {}\n",
                ri.key.cyan(),
                ri.status.dimmed(),
                ri.title
            ));
        }
    }

    if let Some(items) = &pack.items {
        out.push_str(&format!("\n{}:\n", "Unresolved Items".white().bold()));
        for item in items {
            let prio = item
                .priority
                .as_ref()
                .map(|p| p.name.as_str())
                .unwrap_or("");
            let assignee = item
                .assignees
                .first()
                .map(|u| format!(" @{}", u.handle))
                .unwrap_or_default();
            out.push_str(&format!(
                "  {} [{}] {}{} - {}\n",
                item.key.cyan(),
                item.status.name.dimmed(),
                prio.yellow(),
                assignee.dimmed(),
                item.title
            ));
        }
    }

    out.push_str(&format!(
        "\n{}\n",
        "Use -o json for machine-readable output.".dimmed()
    ));
    presenter.render_text(&out)
}
