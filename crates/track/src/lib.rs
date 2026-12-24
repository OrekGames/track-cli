//! Hexagonal core and CLI modules for `track-cli` v3.0.

pub mod adapters;
pub mod app;
pub mod cli;
pub mod color;
pub mod commands;
pub mod config;
pub mod domain;
pub mod errors;
pub mod fsutil;
pub mod output;
pub mod ports;
pub mod token_guard;

#[cfg(feature = "mock")]
pub use adapters::mock;
