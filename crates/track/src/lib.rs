//! Hexagonal core and CLI modules for `track-cli` v3.0.

pub mod adapters;
pub mod app;
pub(crate) mod cli;
pub(crate) mod color;
pub(crate) mod commands;
pub(crate) mod config;
pub mod domain;
mod entrypoint;
pub(crate) mod errors;
pub(crate) mod fsutil;
pub(crate) mod output;
pub mod ports;
pub(crate) mod token_guard;

pub use entrypoint::cli_main;

#[cfg(feature = "mock")]
pub use adapters::mock;

#[cfg(any(test, feature = "mock"))]
pub use adapters::test_http;
