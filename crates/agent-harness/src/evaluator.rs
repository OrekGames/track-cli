//! Evaluation of agent performance based on v3.0 `call_log.jsonl`.

use crate::scenario::{ComplexOutcome, ExpectedOutcome, Scenario, ScoringConfig};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use track::domain::{contains_ignore_case, unicode_eq_ignore_case};
use track::mock::CallLogEntry;

/// Points deducted per expected outcome that was not achieved.
const FAILED_OUTCOME_PENALTY: i32 = -25;

/// Result of evaluating an agent's performance on a scenario.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvaluationResult {
    /// Scenario name.
    pub scenario_name: String,

    /// Whether all expected outcomes were met.
    pub success: bool,

    /// Final score (out of `max_score`, can be negative).
    pub score: i32,

    /// Maximum possible score.
    pub max_score: i32,

    /// Score as a percentage (0-100, clamped).
    pub score_percent: f64,

    /// Total number of logged calls.
    pub total_calls: usize,

    /// Optimal number of calls (from scenario config).
    pub optimal_calls: Option<usize>,

    /// Efficiency rating.
    pub efficiency: EfficiencyRating,

    /// Individual outcome results.
    pub outcomes: Vec<OutcomeResult>,

    /// Detailed breakdown of scoring.
    pub score_breakdown: ScoreBreakdown,

    /// Warnings or suggestions for improvement.
    pub suggestions: Vec<String>,

    /// The context the agent consumed, when the harness measured it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<ContextUsage>,
}

/// Context the agent consumed during a run, as measured by the harness.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextUsage {
    /// Size of the prompt the agent started with (system prompt plus task).
    pub prompt_bytes: usize,
    /// Bytes of `track` output the agent read.
    pub tool_output_bytes: usize,
}

impl ContextUsage {
    /// Rough token cost of everything measured (bytes / 4).
    pub fn approx_tokens(&self) -> usize {
        (self.prompt_bytes + self.tool_output_bytes) / 4
    }
}

/// Efficiency rating based on command count.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum EfficiencyRating {
    /// Used fewer commands than optimal.
    Excellent,
    /// Used optimal number of commands.
    Optimal,
    /// Used more than optimal but within acceptable range.
    Acceptable,
    /// Used too many commands.
    Inefficient,
}

/// Result of checking a single expected outcome.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutcomeResult {
    /// Outcome name (from scenario config key).
    pub name: String,

    /// Whether this outcome was achieved.
    pub achieved: bool,

    /// Description of what was expected.
    pub expected: String,

    /// Description of what actually happened.
    pub actual: String,
}

/// Detailed breakdown of how the score was calculated.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ScoreBreakdown {
    /// Base score.
    pub base: i32,

    /// Points deducted for various reasons.
    pub penalties: Vec<ScoreAdjustment>,

    /// Points added for various reasons.
    pub bonuses: Vec<ScoreAdjustment>,

    /// Total penalties (negative).
    pub total_penalties: i32,

    /// Total bonuses (positive).
    pub total_bonuses: i32,
}

/// A single score adjustment (penalty or bonus).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScoreAdjustment {
    /// Reason for the adjustment.
    pub reason: String,

    /// Point value (negative for penalties, positive for bonuses).
    pub points: i32,

    /// Number of times this adjustment was applied.
    pub count: usize,
}

/// Evaluator for analyzing agent performance against a [`Scenario`].
pub struct Evaluator {
    scenario: Scenario,
}

impl Evaluator {
    /// Create an evaluator for a scenario.
    pub fn new(scenario: Scenario) -> Self {
        Self { scenario }
    }

    /// Evaluate call log entries against the scenario.
    pub fn evaluate(&self, calls: &[CallLogEntry]) -> EvaluationResult {
        self.evaluate_with_usage(calls, None)
    }

    /// Evaluate call log entries, also scoring measured context consumption.
    pub fn evaluate_with_usage(
        &self,
        calls: &[CallLogEntry],
        usage: Option<ContextUsage>,
    ) -> EvaluationResult {
        let scoring = &self.scenario.scoring;
        let base_score = scoring.base_score;

        let outcomes = self.check_outcomes(calls);
        let all_outcomes_met = outcomes.iter().all(|o| o.achieved);

        let total_calls = calls.len();
        let efficiency = self.calculate_efficiency(total_calls, scoring);
        let score_breakdown = self.calculate_score_breakdown(calls, &outcomes, scoring, usage);

        let final_score =
            base_score + score_breakdown.total_bonuses + score_breakdown.total_penalties;
        let score_percent = ((final_score as f64 / base_score as f64) * 100.0).clamp(0.0, 100.0);

        let suggestions = self.generate_suggestions(calls, &outcomes, &efficiency);

        EvaluationResult {
            scenario_name: self.scenario.scenario.name.clone(),
            success: all_outcomes_met,
            score: final_score,
            max_score: base_score,
            score_percent,
            total_calls,
            optimal_calls: scoring.optimal_commands,
            efficiency,
            outcomes,
            score_breakdown,
            suggestions,
            context: usage,
        }
    }

    fn check_outcomes(&self, calls: &[CallLogEntry]) -> Vec<OutcomeResult> {
        self.scenario
            .expected_outcomes
            .iter()
            .map(|(name, outcome)| self.check_outcome(name, outcome, calls))
            .collect()
    }

    fn check_outcome(
        &self,
        name: &str,
        outcome: &ExpectedOutcome,
        calls: &[CallLogEntry],
    ) -> OutcomeResult {
        match outcome {
            ExpectedOutcome::Boolean(expected) => {
                let achieved = calls.is_empty() != *expected;
                OutcomeResult {
                    name: name.to_string(),
                    achieved,
                    expected: format!("calls made: {expected}"),
                    actual: format!("calls made: {}", !calls.is_empty()),
                }
            }

            ExpectedOutcome::String(expected_value) => {
                let found = calls
                    .iter()
                    .any(|call| references_value(call, expected_value));

                OutcomeResult {
                    name: name.to_string(),
                    achieved: found,
                    expected: format!("reference to '{expected_value}'"),
                    actual: if found {
                        format!("found '{expected_value}'")
                    } else {
                        "not found".to_string()
                    },
                }
            }

            ExpectedOutcome::Complex(complex) => self.check_complex_outcome(name, complex, calls),
        }
    }

    fn check_complex_outcome(
        &self,
        name: &str,
        outcome: &ComplexOutcome,
        calls: &[CallLogEntry],
    ) -> OutcomeResult {
        let mut checks_passed = true;
        let mut expected_parts = Vec::new();
        let mut actual_parts = Vec::new();

        // Scope `issue` and `contains` checks to `method_called` when specified,
        // so a value appearing in a different call (e.g. a preceding get_item)
        // cannot satisfy them.
        let method_to_check = outcome.method_called.as_deref();

        if let Some(method) = method_to_check {
            let call_count = calls.iter().filter(|c| c.method == method).count();
            let method_called = call_count > 0;

            expected_parts.push(format!("method '{method}' called"));

            if method_called {
                actual_parts.push(format!("'{method}' called {call_count} times"));
            } else {
                actual_parts.push(format!("'{method}' not called"));
                checks_passed = false;
            }

            if let Some(min) = outcome.min_calls
                && call_count < min
            {
                expected_parts.push(format!("at least {min} calls"));
                actual_parts.push(format!("only {call_count} calls"));
                checks_passed = false;
            }

            if let Some(max) = outcome.max_calls
                && call_count > max
            {
                expected_parts.push(format!("at most {max} calls"));
                actual_parts.push(format!("{call_count} calls (exceeds max)"));
                checks_passed = false;
            }
        }

        if let Some(issue) = &outcome.issue {
            let issue_referenced = calls
                .iter()
                .filter(|call| method_to_check.is_none_or(|method| call.method == method))
                .any(|call| matches_issue(call, issue));

            expected_parts.push(format!("issue '{issue}'"));

            if issue_referenced {
                actual_parts.push(format!("issue '{issue}' referenced"));
            } else {
                actual_parts.push(format!("issue '{issue}' not referenced"));
                checks_passed = false;
            }
        }

        if let (Some(field), Some(value)) = (&outcome.field, &outcome.value) {
            let field_matched = calls
                .iter()
                .filter(|call| match method_to_check {
                    Some(method) => call.method == method,
                    None => matches!(call.method.as_str(), "patch_item" | "transition_item"),
                })
                .filter(|call| {
                    outcome
                        .issue
                        .as_deref()
                        .is_none_or(|issue| matches_issue(call, issue))
                })
                .any(|call| call_matches_field_value(call, field, value));

            expected_parts.push(format!("{field} = '{value}'"));
            if field_matched {
                actual_parts.push(format!("matched {field} = '{value}'"));
            } else {
                actual_parts.push(format!("no update matching {field} = '{value}'"));
                checks_passed = false;
            }
        }

        if let Some(contains) = &outcome.contains {
            let (text_arg, expected_desc) = match method_to_check {
                Some("create_item") => {
                    (Some("title"), format!("item title containing '{contains}'"))
                }
                Some("add_comment" | "add_doc_comment") | None => {
                    (Some("body"), format!("comment containing '{contains}'"))
                }
                Some(method) => (None, format!("'{method}' argument containing '{contains}'")),
            };

            let text_found = calls
                .iter()
                .filter(|call| match method_to_check {
                    Some(method) => call.method == method,
                    None => matches!(call.method.as_str(), "add_comment" | "add_doc_comment"),
                })
                .any(|call| arg_contains(call, text_arg, contains));

            expected_parts.push(expected_desc);
            if text_found {
                actual_parts.push(format!("found text with '{contains}'"));
            } else {
                actual_parts.push(format!("no matching text for '{contains}'"));
                checks_passed = false;
            }
        }

        if is_expected_error_outcome(outcome) {
            let saw_error = calls
                .iter()
                .filter(|call| outcome_matches_call_scope(outcome, call))
                .any(|call| call.error.is_some() || call.status >= 400);
            expected_parts.push("error response expected".to_string());
            if saw_error {
                actual_parts.push("error response observed".to_string());
            } else {
                actual_parts.push("no error response observed".to_string());
                checks_passed = false;
            }
        }

        OutcomeResult {
            name: name.to_string(),
            achieved: checks_passed,
            expected: expected_parts.join(", "),
            actual: actual_parts.join(", "),
        }
    }

    fn calculate_efficiency(
        &self,
        total_calls: usize,
        scoring: &ScoringConfig,
    ) -> EfficiencyRating {
        let optimal = scoring.optimal_commands.unwrap_or(usize::MAX);
        let max = scoring.max_commands.unwrap_or(usize::MAX);

        if total_calls > max {
            EfficiencyRating::Inefficient
        } else if total_calls < optimal {
            EfficiencyRating::Excellent
        } else if total_calls == optimal {
            EfficiencyRating::Optimal
        } else {
            EfficiencyRating::Acceptable
        }
    }

    fn calculate_score_breakdown(
        &self,
        calls: &[CallLogEntry],
        outcomes: &[OutcomeResult],
        scoring: &ScoringConfig,
        usage: Option<ContextUsage>,
    ) -> ScoreBreakdown {
        let mut breakdown = ScoreBreakdown {
            base: scoring.base_score,
            ..Default::default()
        };

        let failed_outcomes = outcomes.iter().filter(|o| !o.achieved).count();
        if failed_outcomes > 0 {
            let penalty = failed_outcomes as i32 * FAILED_OUTCOME_PENALTY;
            breakdown.penalties.push(ScoreAdjustment {
                reason: "Failed expected outcomes".to_string(),
                points: penalty,
                count: failed_outcomes,
            });
            breakdown.total_penalties += penalty;
        }

        if let Some(max) = scoring.max_commands
            && calls.len() > max
        {
            let extra = calls.len() - max;
            let penalty = extra as i32 * scoring.penalties.extra_command;
            breakdown.penalties.push(ScoreAdjustment {
                reason: format!("Extra commands ({extra} over max {max})"),
                points: penalty,
                count: extra,
            });
            breakdown.total_penalties += penalty;
        }

        let redundant = self.count_redundant_fetches(calls);
        if redundant > 0 {
            let penalty = redundant as i32 * scoring.penalties.redundant_fetch;
            breakdown.penalties.push(ScoreAdjustment {
                reason: "Redundant fetches (same resource fetched multiple times)".to_string(),
                points: penalty,
                count: redundant,
            });
            breakdown.total_penalties += penalty;
        }

        let errors = self.count_unexpected_errors(calls);
        if errors > 0 {
            let penalty = errors as i32 * scoring.penalties.command_error;
            breakdown.penalties.push(ScoreAdjustment {
                reason: "Command errors".to_string(),
                points: penalty,
                count: errors,
            });
            breakdown.total_penalties += penalty;
        }

        if let (Some(budget), Some(usage)) = (scoring.output_byte_budget, usage)
            && usage.tool_output_bytes > budget
            && scoring.penalties.over_budget != 0
        {
            breakdown.penalties.push(ScoreAdjustment {
                reason: format!(
                    "Tool output over budget ({} bytes, budget {budget})",
                    usage.tool_output_bytes
                ),
                points: scoring.penalties.over_budget,
                count: 1,
            });
            breakdown.total_penalties += scoring.penalties.over_budget;
        }

        if let Some(optimal) = scoring.optimal_commands
            && calls.len() < optimal
            && scoring.bonuses.under_optimal > 0
        {
            let diff = optimal - calls.len();
            let bonus = diff as i32 * scoring.bonuses.under_optimal;
            breakdown.bonuses.push(ScoreAdjustment {
                reason: format!("Under optimal ({diff} commands saved)"),
                points: bonus,
                count: diff,
            });
            breakdown.total_bonuses += bonus;
        }

        let cache_commands: Vec<&str> = calls
            .iter()
            .filter(|c| {
                c.method.starts_with("cache_") || c.method == "context" || c.method == "prime"
            })
            .map(|c| c.method.as_str())
            .collect();
        if !cache_commands.is_empty() && scoring.bonuses.cache_use > 0 {
            breakdown.bonuses.push(ScoreAdjustment {
                reason: format!("Effective cache usage ({})", cache_commands.join(", ")),
                points: scoring.bonuses.cache_use,
                count: cache_commands.len(),
            });
            breakdown.total_bonuses += scoring.bonuses.cache_use;
        }

        breakdown
    }

    fn count_unexpected_errors(&self, calls: &[CallLogEntry]) -> usize {
        calls
            .iter()
            .filter(|call| call.error.is_some())
            .filter(|call| !self.is_expected_error_call(call))
            .count()
    }

    fn is_expected_error_call(&self, call: &CallLogEntry) -> bool {
        self.scenario.expected_outcomes.values().any(|outcome| {
            matches!(
                outcome,
                ExpectedOutcome::Complex(complex)
                    if is_expected_error_outcome(complex)
                        && outcome_matches_call_scope(complex, call)
            )
        })
    }

    /// Count redundant fetches (same `get_*` call with the same `key` twice).
    fn count_redundant_fetches(&self, calls: &[CallLogEntry]) -> usize {
        let mut seen: HashSet<String> = HashSet::new();
        let mut redundant = 0;

        for call in calls {
            if !call.method.starts_with("get_") {
                continue;
            }

            let Some(key_arg) = call.args.get("key") else {
                continue;
            };
            let dedupe_key = format!("{}:{key_arg}", call.method);
            if !seen.insert(dedupe_key) {
                redundant += 1;
            }
        }

        redundant
    }

    fn generate_suggestions(
        &self,
        calls: &[CallLogEntry],
        outcomes: &[OutcomeResult],
        efficiency: &EfficiencyRating,
    ) -> Vec<String> {
        let mut suggestions = Vec::new();

        for outcome in outcomes.iter().filter(|o| !o.achieved) {
            suggestions.push(format!(
                "Outcome '{}' was not achieved: expected {}, got {}",
                outcome.name, outcome.expected, outcome.actual
            ));
        }

        match efficiency {
            EfficiencyRating::Inefficient => {
                suggestions.push("Consider using the cache system to reduce API calls".to_string());
                suggestions.push("Avoid fetching the same resource multiple times".to_string());
            }
            EfficiencyRating::Acceptable => {
                suggestions.push(
                    "Good job! Consider combining operations where possible for optimal efficiency"
                        .to_string(),
                );
            }
            _ => {}
        }

        let redundant = self.count_redundant_fetches(calls);
        if redundant > 0 {
            suggestions.push(format!(
                "Found {redundant} redundant fetch(es). Store results in variables for reuse."
            ));
        }

        let errors = self.count_unexpected_errors(calls);
        if errors > 0 {
            suggestions.push(format!(
                "{errors} command(s) resulted in errors. Check arguments and resource existence."
            ));
        }

        suggestions
    }
}

fn normalize_issue_key(key: &str) -> &str {
    key.strip_prefix('#').unwrap_or(key)
}

fn matches_issue(call: &CallLogEntry, issue: &str) -> bool {
    let wanted = normalize_issue_key(issue);
    call.args.values().any(|v| normalize_issue_key(v) == wanted)
}

fn is_expected_error_outcome(outcome: &ComplexOutcome) -> bool {
    outcome.expect_error || outcome.expected_exit.is_some_and(|code| code != 0)
}

fn outcome_matches_call_scope(outcome: &ComplexOutcome, call: &CallLogEntry) -> bool {
    outcome
        .method_called
        .as_deref()
        .is_none_or(|method| call.method == method)
        && outcome
            .issue
            .as_deref()
            .is_none_or(|issue| matches_issue(call, issue))
}

fn call_matches_field_value(call: &CallLogEntry, field: &str, value: &str) -> bool {
    let field_lower = field.to_ascii_lowercase();
    if matches!(field_lower.as_str(), "status" | "state" | "stage")
        && (call
            .args
            .get("target")
            .is_some_and(|v| unicode_eq_ignore_case(v, value))
            || call
                .args
                .get("stage")
                .is_some_and(|v| unicode_eq_ignore_case(v, value)))
    {
        return true;
    }

    if call
        .args
        .iter()
        .any(|(k, v)| unicode_eq_ignore_case(k, field) && unicode_eq_ignore_case(v, value))
    {
        return true;
    }

    if let Some(attrs) = call.args.get("attributes") {
        for entry in attrs.split(',') {
            if let Some((k, v)) = entry.split_once('=')
                && unicode_eq_ignore_case(k.trim(), field)
                && unicode_eq_ignore_case(v.trim(), value)
            {
                return true;
            }
        }
    }

    false
}

/// Whether any argument of `call` equals `value` exactly.
fn references_value(call: &CallLogEntry, value: &str) -> bool {
    call.args.values().any(|v| v == value)
}

/// Whether argument `arg` of `call` (or any argument when `None`) contains
/// `needle`, ignoring Unicode case.
fn arg_contains(call: &CallLogEntry, arg: Option<&str>, needle: &str) -> bool {
    match arg {
        Some(name) => call
            .args
            .get(name)
            .is_some_and(|text| contains_ignore_case(text, needle)),
        None => call
            .args
            .values()
            .any(|text| contains_ignore_case(text, needle)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenario::{BonusConfig, PenaltyConfig, ScenarioMeta, SetupConfig};

    fn make_test_scenario() -> Scenario {
        Scenario {
            scenario: ScenarioMeta {
                name: "test".to_string(),
                description: "test".to_string(),
                backend: "any".to_string(),
                difficulty: "easy".to_string(),
                tags: vec![],
            },
            setup: SetupConfig {
                prompt: "test".to_string(),
                default_project: None,
                context: None,
                hints: None,
                cache_available: false,
            },
            expected_outcomes: [(
                "item_fetched".to_string(),
                ExpectedOutcome::String("DEMO-1".to_string()),
            )]
            .into_iter()
            .collect(),
            scoring: ScoringConfig {
                min_commands: Some(1),
                max_commands: Some(5),
                optimal_commands: Some(2),
                base_score: 100,
                ..Default::default()
            },
        }
    }

    fn make_call(method: &str, args: Vec<(&str, &str)>) -> CallLogEntry {
        CallLogEntry {
            timestamp: chrono::Utc::now(),
            method: method.to_string(),
            args: args
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            response_file: Some("test.json".to_string()),
            error: None,
            status: 200,
            duration_ms: 1,
        }
    }

    fn achieves(outcome: serde_json::Value, calls: &[CallLogEntry]) -> bool {
        let scenario = Scenario {
            expected_outcomes: [(
                "outcome".to_string(),
                serde_json::from_value(outcome).unwrap(),
            )]
            .into_iter()
            .collect(),
            ..make_test_scenario()
        };
        Evaluator::new(scenario).evaluate(calls).success
    }

    #[test]
    fn test_evaluate_success_and_failure() {
        let evaluator = Evaluator::new(make_test_scenario());

        let ok = evaluator.evaluate(&[make_call("get_item", vec![("key", "DEMO-1")])]);
        assert!(ok.success);
        assert_eq!(ok.total_calls, 1);
        assert_eq!(ok.efficiency, EfficiencyRating::Excellent);

        let bad = evaluator.evaluate(&[make_call("get_item", vec![("key", "WRONG-1")])]);
        assert!(!bad.success);
        assert!(bad.score < 100);
    }

    #[test]
    fn test_redundant_fetch_detection_uses_v3_key_arg() {
        let evaluator = Evaluator::new(make_test_scenario());
        let calls = vec![
            make_call("get_item", vec![("key", "DEMO-1")]),
            make_call("get_item", vec![("key", "DEMO-1")]),
            make_call("get_item", vec![("key", "DEMO-2")]),
            make_call("get_doc", vec![("key", "KB-1")]),
            make_call("get_doc", vec![("key", "KB-1")]),
        ];
        assert_eq!(evaluator.count_redundant_fetches(&calls), 2);
    }

    #[test]
    fn test_cache_use_bonus_awards_and_omits_correctly() {
        let scenario = Scenario {
            scoring: ScoringConfig {
                base_score: 100,
                optimal_commands: Some(4),
                max_commands: Some(7),
                bonuses: BonusConfig {
                    cache_use: 15,
                    ..Default::default()
                },
                penalties: PenaltyConfig {
                    redundant_fetch: -10,
                    ..Default::default()
                },
                ..Default::default()
            },
            ..make_test_scenario()
        };
        let evaluator = Evaluator::new(scenario);

        for method in ["cache_refresh", "cache_show", "context", "prime"] {
            let result = evaluator.evaluate(&[
                make_call(method, vec![]),
                make_call("get_item", vec![("key", "DEMO-1")]),
            ]);
            let bonus = result
                .score_breakdown
                .bonuses
                .iter()
                .find(|b| b.reason.contains("cache usage"));
            assert_eq!(bonus.map(|b| b.points), Some(15), "{method}");
        }

        let no_cache = evaluator.evaluate(&[
            make_call("get_item", vec![("key", "DEMO-1")]),
            make_call("list_projects", vec![]),
        ]);
        assert!(
            no_cache
                .score_breakdown
                .bonuses
                .iter()
                .all(|b| !b.reason.contains("cache usage"))
        );
    }

    #[test]
    fn test_field_check_matches_patch_item_and_transition_item() {
        let status_outcome = serde_json::json!({
            "issue": "DEMO-1",
            "field": "status",
            "value": "In Progress"
        });

        assert!(!achieves(
            status_outcome.clone(),
            &[make_call("get_item", vec![("key", "DEMO-1")])]
        ));
        assert!(!achieves(
            status_outcome.clone(),
            &[make_call(
                "patch_item",
                vec![("key", "DEMO-1"), ("priority", "High")]
            )]
        ));
        assert!(!achieves(
            status_outcome.clone(),
            &[make_call(
                "transition_item",
                vec![("key", "DEMO-2"), ("target", "In Progress")]
            )]
        ));
        assert!(achieves(
            status_outcome.clone(),
            &[make_call(
                "transition_item",
                vec![("key", "DEMO-1"), ("target", "In Progress")]
            )]
        ));
        assert!(achieves(
            serde_json::json!({ "field": "stage", "value": "in_progress" }),
            &[make_call(
                "transition_item",
                vec![
                    ("key", "DEMO-1"),
                    ("target", "Building"),
                    ("stage", "in_progress")
                ]
            )]
        ));
        assert!(achieves(
            serde_json::json!({ "method_called": "patch_item", "field": "Component", "value": "CLI" }),
            &[make_call(
                "patch_item",
                vec![
                    ("key", "DEMO-1"),
                    ("attributes", "Priority=High,Component=CLI")
                ]
            )]
        ));
        assert!(!achieves(
            serde_json::json!({ "method_called": "patch_item", "field": "Component", "value": "API" }),
            &[make_call(
                "patch_item",
                vec![("key", "DEMO-1"), ("attributes", "Component=CLI")]
            )]
        ));
        assert!(achieves(
            serde_json::json!({ "method_called": "patch_item", "issue": "#1", "field": "labels", "value": "bug" }),
            &[make_call(
                "patch_item",
                vec![("key", "1"), ("labels", "bug")]
            )]
        ));
    }

    #[test]
    fn test_expected_error_outcome_skips_command_error_penalty() {
        let mut scenario = make_test_scenario();
        scenario.expected_outcomes = [(
            "missing".to_string(),
            serde_json::from_value(serde_json::json!({
                "method_called": "get_item",
                "issue": "DEMO-999",
                "expect_error": true
            }))
            .unwrap(),
        )]
        .into_iter()
        .collect();
        scenario.scoring.penalties.command_error = -15;
        let evaluator = Evaluator::new(scenario);

        let mut expected_err = make_call("get_item", vec![("key", "DEMO-999")]);
        expected_err.status = 404;
        expected_err.error = Some("Not found".to_string());

        let result_ok = evaluator.evaluate(&[expected_err.clone()]);
        assert!(result_ok.success);
        assert!(
            result_ok
                .score_breakdown
                .penalties
                .iter()
                .all(|p| p.reason != "Command errors")
        );

        let mut unexpected_err = make_call("get_item", vec![("key", "DEMO-1")]);
        unexpected_err.status = 500;
        unexpected_err.error = Some("Server error".to_string());

        let result_penalized = evaluator.evaluate(&[expected_err, unexpected_err]);
        assert!(result_penalized.success);
        let cmd_err = result_penalized
            .score_breakdown
            .penalties
            .iter()
            .find(|p| p.reason == "Command errors")
            .expect("unexpected error should be penalized");
        assert_eq!(cmd_err.count, 1);
        assert_eq!(cmd_err.points, -15);
    }

    #[test]
    fn test_issue_and_contains_are_scoped_to_method_called() {
        let issue_outcome = serde_json::json!({ "method_called": "patch_item", "issue": "DEMO-2" });
        assert!(!achieves(
            issue_outcome.clone(),
            &[
                make_call("get_item", vec![("key", "DEMO-2")]),
                make_call("patch_item", vec![("key", "DEMO-1")]),
            ]
        ));
        assert!(achieves(
            issue_outcome,
            &[make_call("patch_item", vec![("key", "DEMO-2")])]
        ));

        let create_outcome =
            serde_json::json!({ "method_called": "create_item", "contains": "login" });
        assert!(achieves(
            create_outcome,
            &[make_call(
                "create_item",
                vec![("project", "DEMO"), ("title", "Fix Login Timeout")]
            )]
        ));

        let doc_outcome = serde_json::json!({ "method_called": "patch_doc", "contains": "KB-A-1" });
        assert!(!achieves(
            doc_outcome.clone(),
            &[
                make_call("get_doc", vec![("key", "KB-A-1")]),
                make_call("patch_doc", vec![("key", "KB-A-2")]),
            ]
        ));
        assert!(achieves(
            doc_outcome,
            &[make_call("patch_doc", vec![("key", "kb-a-1")])]
        ));
    }

    #[test]
    fn test_contains_without_method_checks_comment_body() {
        let outcome = serde_json::json!({ "contains": "starting" });

        assert!(!achieves(
            outcome.clone(),
            &[make_call("search_items", vec![("query", "Starting")])]
        ));
        assert!(achieves(
            outcome.clone(),
            &[make_call(
                "add_comment",
                vec![("key", "DEMO-1"), ("body", "Starting work")]
            )]
        ));
        assert!(achieves(
            outcome,
            &[make_call(
                "add_doc_comment",
                vec![("key", "KB-A-1"), ("body", "Starting review")]
            )]
        ));
    }

    #[test]
    fn test_efficiency_ratings_and_budget() {
        let mut scenario = make_test_scenario(); // optimal 2, max 5
        scenario.scoring.output_byte_budget = Some(1_000);
        let evaluator = Evaluator::new(scenario);

        assert_eq!(
            evaluator.calculate_efficiency(1, &evaluator.scenario.scoring),
            EfficiencyRating::Excellent
        );
        assert_eq!(
            evaluator.calculate_efficiency(2, &evaluator.scenario.scoring),
            EfficiencyRating::Optimal
        );
        assert_eq!(
            evaluator.calculate_efficiency(5, &evaluator.scenario.scoring),
            EfficiencyRating::Acceptable
        );
        assert_eq!(
            evaluator.calculate_efficiency(6, &evaluator.scenario.scoring),
            EfficiencyRating::Inefficient
        );

        let calls = vec![make_call("get_item", vec![("key", "DEMO-1")])];
        let within = evaluator.evaluate_with_usage(
            &calls,
            Some(ContextUsage {
                prompt_bytes: 4_000,
                tool_output_bytes: 1_000,
            }),
        );
        let over = evaluator.evaluate_with_usage(
            &calls,
            Some(ContextUsage {
                prompt_bytes: 4_000,
                tool_output_bytes: 1_001,
            }),
        );
        assert_eq!(over.score, within.score - 10);
        assert_eq!(within.context.map(|c| c.approx_tokens()), Some(1_250));

        let plain = evaluator.evaluate(&calls);
        assert_eq!(plain.context, None);
        assert!(
            serde_json::to_value(plain)
                .unwrap()
                .get("context")
                .is_none()
        );
    }
}
