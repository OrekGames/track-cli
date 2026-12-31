//! Hexagonal core and CLI modules for `track-cli` v3.0.

pub mod adapters;
pub mod app;
pub(crate) mod cli;
pub(crate) mod commands;
pub(crate) mod config;
mod entrypoint;
pub(crate) mod errors;
pub(crate) mod fsutil;
pub(crate) mod output;
pub(crate) mod token_guard;

pub use entrypoint::cli_main;
pub use track_core::{domain, ports};

#[cfg(feature = "mock")]
pub use adapters::mock;

#[cfg(any(test, feature = "mock"))]
pub use adapters::test_http;
