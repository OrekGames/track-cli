//! `track context` handler over `ContextPackService`.

use anyhow::Result;

use crate::app::{AppContext, ContextOpts, PrimeOpts};
use crate::cli::ContextArgs;
use crate::output::{ITEM_HEADER, Presenter, item_row};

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

    let prime = ctx.context_pack().build_prime(&PrimeOpts {
        project: args.project.clone(),
        max_values: crate::cli::DEFAULT_PRIME_MAX_VALUES,
    });
    let mut out = super::prime::render_prime_text(&prime);
    if let Some(items) = &pack.items {
        out.push_str(&format!(
            "unresolved items ({}):\n{ITEM_HEADER}\n",
            items.len()
        ));
        for item in items {
            out.push_str(&item_row(item));
            out.push('\n');
        }
    }
    presenter.render_text(&out)
}
