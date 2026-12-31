//! Offline scenario evaluation and mock call-log management subcommands
//! absorbed from `track eval` into `track-agent`.

use crate::OutputFormat;
use crate::evaluator::{EvaluationResult, Evaluator};
use crate::scenario::Scenario;
use anyhow::Result;
use colored::Colorize;
use std::path::{Path, PathBuf};
use track::mock;

/// Load every `<dir>/scenario.toml` under `path`, sorted by directory path so
/// listing and batch evaluation output are stable across filesystems.
///
/// Unloadable scenarios emit a warning on stderr instead of being skipped silently.
pub(crate) fn discover_scenarios(path: &Path) -> Result<Vec<(PathBuf, Scenario)>> {
    let entries = std::fs::read_dir(path)
        .map_err(|e| anyhow::anyhow!("Failed to read scenarios directory: {e}"))?;

    let mut scenarios = Vec::new();
    for entry in entries.flatten() {
        let scenario_file = entry.path().join("scenario.toml");
        if !scenario_file.exists() {
            continue;
        }
        match Scenario::load(&scenario_file) {
            Ok(scenario) => scenarios.push((entry.path(), scenario)),
            Err(e) => eprintln!("Warning: Skipping {}: {e}", scenario_file.display()),
        }
    }
    scenarios.sort_by(|(a, _), (b, _)| a.cmp(b));
    Ok(scenarios)
}

/// Evaluate a scenario's existing `call_log.jsonl` without running an LLM session.
pub(crate) fn evaluate_scenario(
    scenario_dir: &Path,
    min_score: u8,
    format: OutputFormat,
) -> Result<()> {
    let scenario_data = Scenario::load_from_dir(scenario_dir)
        .map_err(|e| anyhow::anyhow!("Failed to load scenario: {e}"))?;
    let calls = mock::read_call_log(scenario_dir)
        .map_err(|e| anyhow::anyhow!("Failed to read call log: {e}"))?;

    if calls.is_empty() {
        return Err(anyhow::anyhow!(
            "Call log is empty. Run commands with {}={} first.",
            mock::MOCK_DIR_ENV,
            scenario_dir.display()
        ));
    }

    let result = Evaluator::new(scenario_data).evaluate(&calls);
    print_eval_result(&result, format)?;

    if !result.success {
        return Err(anyhow::anyhow!("Not all expected outcomes were achieved"));
    }
    if result.score_percent < f64::from(min_score) {
        return Err(anyhow::anyhow!(
            "Score {:.0}% is below minimum required {}%",
            result.score_percent,
            min_score
        ));
    }

    Ok(())
}

/// Evaluate every scenario under `path` that has a non-empty `call_log.jsonl`.
pub(crate) fn evaluate_all_scenarios(
    path: &Path,
    min_score: u8,
    fail_fast: bool,
    format: OutputFormat,
) -> Result<()> {
    let scenarios = discover_scenarios(path)?;
    if scenarios.is_empty() {
        return Err(anyhow::anyhow!("No scenarios found in {}", path.display()));
    }

    let mut results: Vec<serde_json::Value> = Vec::new();
    let mut all_passed = true;

    for (scenario_path, scenario_data) in &scenarios {
        let calls = match mock::read_call_log(scenario_path) {
            Ok(c) => c,
            Err(e) => {
                eprintln!(
                    "Warning: Failed to read call log for {}: {e}",
                    scenario_data.scenario.name
                );
                continue;
            }
        };

        if calls.is_empty() {
            if matches!(format, OutputFormat::Text) {
                println!(
                    "{}: {} - {}",
                    "SKIP".yellow(),
                    scenario_data.scenario.name,
                    "empty call log".dimmed()
                );
            }
            continue;
        }

        let result = Evaluator::new(scenario_data.clone()).evaluate(&calls);
        let passed = result.score_percent >= f64::from(min_score) && result.success;
        if !passed {
            all_passed = false;
        }
        results.push(serde_json::json!({
            "scenario": scenario_data.scenario.name,
            "passed": passed,
            "score": result.score,
            "score_percent": result.score_percent,
            "total_calls": result.total_calls,
            "success": result.success,
        }));

        if !passed && fail_fast {
            break;
        }
    }

    print_batch_summary("Evaluation Results", &results, all_passed, format)?;

    if !all_passed {
        return Err(anyhow::anyhow!("One or more scenarios failed"));
    }
    Ok(())
}

/// Print a batch summary table (or JSON envelope) shared by `evaluate-all` and `run-all`.
pub(crate) fn print_batch_summary(
    heading: &str,
    results: &[serde_json::Value],
    all_passed: bool,
    format: OutputFormat,
) -> Result<()> {
    let passed_count = results
        .iter()
        .filter(|r| r["passed"].as_bool().unwrap_or(false))
        .count();
    match format {
        OutputFormat::Json => {
            let output = serde_json::json!({
                "all_passed": all_passed,
                "total": results.len(),
                "passed": passed_count,
                "failed": results.len() - passed_count,
                "results": results,
            });
            println!("{}", serde_json::to_string_pretty(&output)?);
        }
        OutputFormat::Text => {
            println!("\n{}", heading.white().bold());
            println!("{}", "=".repeat(60));
            for entry in results {
                let passed = entry["passed"].as_bool().unwrap_or(false);
                let status = if passed { "PASS".green() } else { "FAIL".red() };
                let name = entry["scenario"].as_str().unwrap_or("?");
                let score_percent = entry["score_percent"].as_f64().unwrap_or(0.0);
                let total_calls = entry["total_calls"].as_u64().unwrap_or(0);
                println!(
                    "  {} {} - {:.0}% ({} calls)",
                    status,
                    name.cyan(),
                    score_percent,
                    total_calls
                );
            }
            println!("{}", "-".repeat(60));
            let icon = if all_passed {
                "✓".green().bold()
            } else {
                "✗".red().bold()
            };
            println!(
                "  {} {}/{} scenarios passed\n",
                icon,
                passed_count,
                results.len()
            );
        }
    }
    Ok(())
}

/// Print whether `TRACK_MOCK_DIR` is currently enabled.
pub(crate) fn print_status(format: OutputFormat) -> Result<()> {
    let mock_dir = mock::get_mock_dir();
    match format {
        OutputFormat::Json => {
            let status = serde_json::json!({
                "mock_enabled": mock_dir.is_some(),
                "mock_dir": mock_dir,
                "env_var": mock::MOCK_DIR_ENV,
            });
            println!("{}", serde_json::to_string_pretty(&status)?);
        }
        OutputFormat::Text => {
            println!("{}:", "Mock System Status".white().bold());
            println!("  Environment variable: {}", mock::MOCK_DIR_ENV.cyan());
            if let Some(dir) = &mock_dir {
                println!("  Status: {}", "ENABLED".green().bold());
                println!("  Mock directory: {}", dir.display());
                println!(
                    "\n  {} All track commands will use mock responses.",
                    "Note:".yellow()
                );
            } else {
                println!("  Status: {}", "disabled".dimmed());
                println!(
                    "\n  To enable: {}",
                    "export TRACK_MOCK_DIR=./fixtures/scenarios/<name>".cyan()
                );
            }
        }
    }
    Ok(())
}

/// Clear (or create empty) `call_log.jsonl` for one scenario directory.
pub(crate) fn clear_one(scenario_dir: &Path, format: OutputFormat) -> Result<()> {
    if !scenario_dir.is_dir() {
        return Err(anyhow::anyhow!(
            "Scenario directory '{}' does not exist",
            scenario_dir.display()
        ));
    }
    mock::clear_call_log(scenario_dir)?;
    let log_path = mock::call_log_path(scenario_dir);

    match format {
        OutputFormat::Json => {
            let out = serde_json::json!({
                "success": true,
                "path": log_path.display().to_string(),
            });
            println!("{}", serde_json::to_string_pretty(&out)?);
        }
        OutputFormat::Text => {
            println!("{} {}", "Cleared:".green(), log_path.display());
        }
    }
    Ok(())
}

/// Clear every existing `call_log.jsonl` inside scenario subdirectories under `path`.
pub(crate) fn clear_all(path: &Path, format: OutputFormat) -> Result<()> {
    let entries = std::fs::read_dir(path)
        .map_err(|e| anyhow::anyhow!("Failed to read scenarios directory: {e}"))?;

    let mut cleared = 0usize;
    for entry in entries.flatten() {
        let log_path = mock::call_log_path(&entry.path());
        if log_path.exists() {
            mock::clear_call_log(&entry.path())?;
            cleared += 1;
        }
    }

    match format {
        OutputFormat::Json => {
            let out = serde_json::json!({
                "success": true,
                "cleared": cleared,
            });
            println!("{}", serde_json::to_string_pretty(&out)?);
        }
        OutputFormat::Text => {
            println!("{} {cleared} scenario call logs", "Cleared:".green());
        }
    }
    Ok(())
}

fn print_eval_result(result: &EvaluationResult, format: OutputFormat) -> Result<()> {
    match format {
        OutputFormat::Json => {
            println!("{}", serde_json::to_string_pretty(result)?);
        }
        OutputFormat::Text => {
            println!(
                "\n{}: {}",
                "Scenario".white().bold(),
                result.scenario_name.cyan()
            );
            println!("{}", "=".repeat(60));

            let status = if result.success {
                "PASS".green().bold()
            } else {
                "FAIL".red().bold()
            };
            println!("\n{}: {}", "Result".white().bold(), status);
            println!(
                "{}: {}/{} ({:.0}%)",
                "Score".white().bold(),
                result.score,
                result.max_score,
                result.score_percent
            );
            println!(
                "{}: {} (optimal: {})",
                "Commands".white().bold(),
                result.total_calls,
                result
                    .optimal_calls
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "N/A".to_string())
            );
            println!("{}: {:?}", "Efficiency".white().bold(), result.efficiency);

            print_outcomes_and_suggestions(result);
            if !result.score_breakdown.penalties.is_empty()
                || !result.score_breakdown.bonuses.is_empty()
            {
                println!("\n{}:", "Score Breakdown".white().bold());
                println!("  Base: {}", result.score_breakdown.base);
                for bonus in &result.score_breakdown.bonuses {
                    println!(
                        "  {} {} (x{})",
                        format!("+{}", bonus.points).green(),
                        bonus.reason,
                        bonus.count
                    );
                }
                for penalty in &result.score_breakdown.penalties {
                    println!(
                        "  {} {} (x{})",
                        penalty.points.to_string().red(),
                        penalty.reason,
                        penalty.count
                    );
                }
            }
            println!();
        }
    }
    Ok(())
}

/// Print expected outcomes and suggestions for a single evaluated scenario.
pub(crate) fn print_outcomes_and_suggestions(result: &EvaluationResult) {
    println!("\n{}:", "Expected Outcomes".white().bold());
    for outcome in &result.outcomes {
        let icon = if outcome.achieved {
            "✓".green()
        } else {
            "✗".red()
        };
        println!("  {} {}", icon, outcome.name);
        if !outcome.achieved {
            println!("    Expected: {}", outcome.expected.dimmed());
            println!("    Actual:   {}", outcome.actual.yellow());
        }
    }

    if !result.suggestions.is_empty() {
        println!("\n{}:", "Suggestions".white().bold());
        for suggestion in &result.suggestions {
            println!("  • {}", suggestion.yellow());
        }
    }
}
