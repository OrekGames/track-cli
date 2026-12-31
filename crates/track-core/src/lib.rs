//! Portable issue tracking model, backend contracts and application services for Track.
//!
//! The host provides all concrete backends, storage and transport.

pub mod app;
pub mod domain;
pub mod ports;

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
