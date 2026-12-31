use std::fs;

use clap::Parser;
use serde_json::{Value, json};
use tempfile::{NamedTempFile, TempDir};
use track_core::test_support::InMemoryMetadataCache;

use super::{Contract, Probe};
use crate::app::AppContext;
use crate::cli::Cli;
use crate::domain::ResumeJournal;
use crate::entrypoint::{dispatch_online, output_options};
use crate::errors::{self, AlreadyReported, ErrorReport};
use crate::output::Presenter;

pub(super) struct Driver {
    pub backend: Box<dyn Probe>,
    default_project: Option<&'static str>,
    dir: TempDir,
}

impl Driver {
    pub fn new(spec: Contract) -> Self {
        let backend = (spec.open)();
        assert_eq!(backend.capabilities().backend_kind, spec.name);
        Self {
            backend,
            default_project: spec.default_project,
            dir: tempfile::tempdir().unwrap(),
        }
    }

    pub fn run(&self, args: &[&str]) -> Reply {
        let cli = Cli::try_parse_from(
            ["track", "--no-cache", "-o", "jsonl"]
                .into_iter()
                .chain(args.iter().copied()),
        )
        .unwrap();
        let name = self.backend.capabilities().backend_kind.as_ref();
        let cache = InMemoryMetadataCache::new(name, "contract");
        let ctx = AppContext::new(
            self.backend.as_ref(),
            &cache,
            name,
            "http://127.0.0.1:1",
            "contract",
        )
        .with_default_project(self.default_project.map(str::to_owned))
        .with_use_cache(!cli.no_cache);
        let file = NamedTempFile::new_in(&self.dir).unwrap();
        let opts = output_options(&cli).unwrap();
        let presenter = Presenter::recording(&opts, file.as_file());
        let error = dispatch_online(&ctx, &cli, None, &presenter)
            .err()
            .map(|err| {
                if let Some(reported) = err.downcast_ref::<AlreadyReported>() {
                    let report = errors::describe(&reported.source);
                    assert_eq!(reported.exit_code, report.exit_code);
                    report
                } else {
                    errors::describe(&err)
                }
            });
        let output = fs::read_to_string(file.path()).unwrap();
        let rows = output
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        Reply {
            rows,
            error,
            command: format!("{name} {args:?}"),
        }
    }

    /// Exercise the real file parser, journal and command output, including retries.
    pub fn apply(&self, ops: Value, flags: &[&str]) -> Reply {
        let path = self.dir.path().join("plan.json");
        fs::write(&path, json!({"version":3,"operations":ops}).to_string()).unwrap();
        let mut args = vec!["apply", path.to_str().unwrap()];
        args.extend_from_slice(flags);
        self.run(&args)
    }

    pub fn journal(&self) -> ResumeJournal {
        let bytes = fs::read(self.dir.path().join("journal.json")).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    pub fn resume(&self, ops: Value) -> Reply {
        let path = self.dir.path().join("journal.json");
        self.apply(ops, &["--resume", path.to_str().unwrap()])
    }
}

#[derive(Debug)]
pub(super) struct Reply {
    rows: Vec<Value>,
    error: Option<ErrorReport>,
    command: String,
}

impl Reply {
    #[track_caller]
    pub fn one(mut self) -> Value {
        assert!(self.error.is_none(), "{}: {self:?}", self.command);
        assert_eq!(self.rows.len(), 1, "{}: {self:?}", self.command);
        self.rows.pop().unwrap()
    }

    #[track_caller]
    pub fn rejected(self, code: &str) {
        assert!(
            self.failure_rows(code, 5).is_empty(),
            "unexpected output on rejection"
        );
    }

    #[track_caller]
    pub fn failed_plan(self, code: &str, exit: u8) -> Value {
        let mut rows = self.failure_rows(code, exit);
        assert_eq!(rows.len(), 1, "missing or extra failed plan output");
        rows.pop().unwrap()
    }

    #[track_caller]
    fn failure_rows(self, code: &str, exit: u8) -> Vec<Value> {
        let actual = self.error.as_ref().map(|e| (e.code, e.exit_code));
        assert_eq!(actual, Some((code, exit)), "{}: {self:?}", self.command);
        self.rows
    }
}
