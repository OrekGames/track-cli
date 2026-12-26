//! `track doctor` — non-mutating backend capability and connectivity audit.

use anyhow::{Result, anyhow};
use colored::Colorize;
use serde::Serialize;

use crate::app::{AppContext, BackendDiagnostic, CheckResult, CheckStatus, DiagnosticOpts};
use crate::cli::{Backend, Cli, DoctorArgs};
use crate::config::Config;
use crate::output::Presenter;

#[derive(Serialize)]
struct DoctorSummary {
    backends_checked: usize,
    ok: usize,
    degraded: usize,
    failed: usize,
}

#[derive(Serialize)]
struct DoctorReport {
    summary: DoctorSummary,
    backends: Vec<BackendDiagnostic>,
}

pub fn handle_doctor(cli: &Cli, args: &DoctorArgs, presenter: &Presenter<'_>) -> Result<()> {
    let effective = cli
        .backend
        .unwrap_or_else(|| crate::config::resolve_backend(cli.config.as_deref()));
    let backends = if args.all_backends {
        let raw = Config::load_raw(cli.config.clone())?;
        let mut selected = raw.configured_backends();
        if let Some(explicit) = cli.backend
            && !selected.contains(&explicit)
        {
            selected.push(explicit);
        }
        if selected.is_empty() {
            selected.push(effective);
        }
        Backend::ALL
            .into_iter()
            .filter(|b| selected.contains(b))
            .collect()
    } else {
        vec![effective]
    };

    let diag_opts = DiagnosticOpts {
        project: args.project.clone(),
        write_check: args.write_check.is_some(),
    };

    let mut reports = Vec::new();
    for backend in backends {
        reports.push(audit_backend(
            cli,
            backend,
            backend == effective,
            &diag_opts,
        ));
    }

    let summary = DoctorSummary {
        backends_checked: reports.len(),
        ok: reports
            .iter()
            .filter(|r| r.status == CheckStatus::Ok)
            .count(),
        degraded: reports
            .iter()
            .filter(|r| r.status == CheckStatus::Degraded)
            .count(),
        failed: reports
            .iter()
            .filter(|r| r.status == CheckStatus::Failed)
            .count(),
    };
    let report = DoctorReport {
        summary,
        backends: reports,
    };

    if presenter.is_json() {
        presenter.render_json(&report)?;
    } else {
        render_text(&report, presenter)?;
    }

    if args.strict {
        let failed_checks: usize = report
            .backends
            .iter()
            .flat_map(|b| &b.checks)
            .filter(|c| c.status == CheckStatus::Failed)
            .count();
        let failed_backends: usize = report
            .backends
            .iter()
            .filter(|b| b.status == CheckStatus::Failed)
            .count();
        if failed_checks > 0 || failed_backends > 0 {
            return Err(anyhow!(
                "doctor: {failed_checks} check(s) and {failed_backends} backend(s) failed under --strict"
            ));
        }
    }
    Ok(())
}

fn audit_backend(
    cli: &Cli,
    backend: Backend,
    apply_cli_overrides: bool,
    opts: &DiagnosticOpts,
) -> BackendDiagnostic {
    let mut checks = Vec::new();
    let config = match Config::load(cli.config.clone(), backend) {
        Ok(mut c) => {
            if apply_cli_overrides {
                c.merge_with_cli(cli.url.clone(), cli.token.clone());
            }
            c
        }
        Err(e) => {
            checks.push(CheckResult::failed("config_valid", format!("{e:#}")));
            return BackendDiagnostic {
                backend: backend.to_string(),
                status: CheckStatus::Failed,
                capabilities: Default::default(),
                checks,
                recommendation: Some(
                    "Fix configuration syntax or missing fields before running doctor.".to_string(),
                ),
            };
        }
    };

    let (cli_url, cli_token) = if apply_cli_overrides {
        (cli.url.as_deref(), cli.token.as_deref())
    } else {
        (None, None)
    };
    let config_ok = config
        .validate(backend)
        .and_then(|()| {
            crate::token_guard::ensure_token_destination_allowed(
                cli.config.as_deref(),
                backend,
                cli_url,
                cli_token,
                &config,
            )
        })
        .map(|()| checks.push(CheckResult::ok("config_valid")))
        .map_err(|e| checks.push(CheckResult::failed("config_valid", e.to_string())))
        .is_ok();

    #[cfg(feature = "mock")]
    let backend_port: Option<Box<dyn crate::ports::Backend>> =
        if let Some(mock_dir) = crate::adapters::mock::get_mock_dir() {
            match crate::adapters::mock::MockBackend::new(&mock_dir) {
                Ok(mock) => Some(Box::new(mock)),
                Err(e) => {
                    checks.push(CheckResult::failed(
                        "auth_connectivity",
                        format!("failed to initialize mock backend: {e}"),
                    ));
                    None
                }
            }
        } else if config_ok {
            match super::build_backend(backend, &config) {
                Ok(b) => Some(b),
                Err(e) => {
                    checks.push(CheckResult::failed(
                        "auth_connectivity",
                        format!("failed to build client: {e:#}"),
                    ));
                    None
                }
            }
        } else {
            None
        };

    #[cfg(not(feature = "mock"))]
    let backend_port: Option<Box<dyn crate::ports::Backend>> = if config_ok {
        match super::build_backend(backend, &config) {
            Ok(b) => Some(b),
            Err(e) => {
                checks.push(CheckResult::failed(
                    "auth_connectivity",
                    format!("failed to build client: {e:#}"),
                ));
                None
            }
        }
    } else {
        None
    };

    let Some(port) = backend_port else {
        return BackendDiagnostic {
            backend: backend.to_string(),
            status: CheckStatus::Failed,
            capabilities: Default::default(),
            checks,
            recommendation: Some(
                "Backend is not usable: fix configuration or credentials.".to_string(),
            ),
        };
    };

    let cache = super::open_cache(backend, &config, cli.config.as_deref());
    let scope = super::cache_scope(backend, &config);
    let base_url = config.url.as_deref().unwrap_or("unknown");
    let backend_name = backend.to_string();
    let ctx = AppContext::new(port.as_ref(), &cache, &backend_name, base_url, &scope)
        .with_default_project(config.default_project.clone());

    let mut diag = ctx.doctor().probe(opts);
    // Prepend local config_valid check ahead of live probes.
    checks.extend(diag.checks);
    diag.checks = checks;
    diag
}

fn render_text(report: &DoctorReport, presenter: &Presenter<'_>) -> Result<()> {
    let mut out = String::new();
    for backend in &report.backends {
        let status_label = match backend.status {
            CheckStatus::Ok => "ok".green().bold().to_string(),
            CheckStatus::Degraded => "degraded".yellow().bold().to_string(),
            CheckStatus::Failed => "failed".red().bold().to_string(),
            CheckStatus::Skipped => "skipped".dimmed().to_string(),
        };
        out.push_str(&format!(
            "{} [{}]\n",
            backend.backend.cyan().bold(),
            status_label
        ));
        for check in &backend.checks {
            let tag = match check.status {
                CheckStatus::Ok => "OK".green().to_string(),
                CheckStatus::Degraded => "WARN".yellow().to_string(),
                CheckStatus::Failed => "FAIL".red().to_string(),
                CheckStatus::Skipped => "SKIP".dimmed().to_string(),
            };
            let msg = check
                .message
                .as_deref()
                .map(|m| format!(" — {m}"))
                .unwrap_or_default();
            out.push_str(&format!("  [{tag}] {}{msg}\n", check.name));
        }
        if let Some(rec) = &backend.recommendation {
            out.push_str(&format!("  Hint: {rec}\n"));
        }
        out.push('\n');
    }
    out.push_str(&format!(
        "Summary: {} checked ({} ok, {} degraded, {} failed)\n",
        report.summary.backends_checked,
        report.summary.ok,
        report.summary.degraded,
        report.summary.failed
    ));
    presenter.render_text(&out)
}
