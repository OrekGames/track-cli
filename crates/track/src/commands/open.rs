//! `track open` and `track <KEY> [--full]` shortcut handlers.

use anyhow::Result;
use colored::Colorize;

use crate::app::AppContext;
use crate::output::Presenter;

/// Open a work item or the tracker dashboard in the default browser using
/// [`CorePort::web_url`](crate::ports::CorePort::web_url).
pub fn handle_open(
    ctx: &AppContext<'_>,
    id: Option<&str>,
    presenter: &Presenter<'_>,
) -> Result<()> {
    let url = ctx.backend.web_url(id)?;
    let opened = open::that(&url).is_ok();

    if presenter.is_json() {
        if opened {
            presenter.render_json(&serde_json::json!({
                "success": true,
                "url": url,
            }))?;
        } else {
            presenter.render_json(&serde_json::json!({
                "success": false,
                "url": url,
                "error": "Failed to open browser",
            }))?;
        }
        return Ok(());
    }

    if opened {
        if let Some(item_key) = id {
            presenter.render_text(&format!(
                "Opening {} in browser...\n",
                item_key.cyan().bold()
            ))?;
        } else {
            presenter.render_text("Opening dashboard in browser...\n")?;
        }
    } else {
        presenter.render_text(&format!("Could not open browser. URL: {}\n", url.cyan()))?;
    }
    Ok(())
}

/// Check if a string looks like a work item key (e.g., `PROJ-123`).
pub fn is_issue_id(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 2
        && !parts[0].is_empty()
        && parts[0].chars().all(|c| c.is_ascii_alphanumeric())
        && !parts[1].is_empty()
        && parts[1].chars().all(|c| c.is_ascii_digit())
}

/// Extract the work item key from a `track PROJ-123 [--full]` shortcut, or
/// return an error for an unrecognized subcommand.
pub fn shortcut_issue_id(args: &[String]) -> Result<&str> {
    match args.first() {
        Some(id) if is_issue_id(id) => Ok(id),
        Some(cmd) => Err(anyhow::anyhow!(
            "unrecognized subcommand '{cmd}'. Run 'track --help' for usage."
        )),
        None => Err(anyhow::anyhow!(
            "unrecognized subcommand. Run 'track --help' for usage."
        )),
    }
}

/// `track PROJ-123 [--full]` shorthand for `track issue get PROJ-123 [--full]`.
pub fn handle_issue_shortcut(
    ctx: &AppContext<'_>,
    args: &[String],
    presenter: &Presenter<'_>,
) -> Result<()> {
    let key = shortcut_issue_id(args)?;
    let full = args.iter().any(|a| a == "--full");
    let view = ctx.items().get(key, full, 100)?;
    if presenter.is_json() {
        if full {
            presenter.render_json(&view)
        } else {
            presenter.render_json(&view.item)
        }
    } else {
        presenter.render_item(&view.item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_issue_id_validates_key_shape() {
        assert!(is_issue_id("PROJ-123"));
        assert!(is_issue_id("A-1"));
        assert!(is_issue_id("proj-123"));
        assert!(is_issue_id("MY2PROJ-99"));

        assert!(!is_issue_id("PROJ123"));
        assert!(!is_issue_id("-123"));
        assert!(!is_issue_id("PROJ-"));
        assert!(!is_issue_id("PROJ-SUB-123"));
        assert!(!is_issue_id("PROJ-abc"));
        assert!(!is_issue_id("PR@J-123"));
        assert!(!is_issue_id(""));
    }
}
