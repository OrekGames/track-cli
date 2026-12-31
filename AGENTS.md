# Working on Track

- Read [the architecture](docs/architecture.md) before changing shared behavior.
  [The implementation plan](docs/design/531-architecture-implementation.md) records the migration and its checks.
- Keep issue semantics in the core, provider translation in adapters, and parsing and rendering in the CLI.
  Use schemas and capabilities for backend differences.
- For a behavior fix, add a regression test. When both paths exist, compare the direct command
  and `track apply` using fixtures or `MockHttp`. Check the actual write and the dry run.
- Run focused tests while editing Rust. Before handoff, run `cargo fmt --all -- --check`
  and `cargo test --workspace --all-features`. See [CI](.github/workflows/ci.yml) for lint and feature checks.
- Use offline tests by default. For authorized live tests, use the agreed target, clean up records
  you create, and keep credentials and private tracker data out of commits and reports.
