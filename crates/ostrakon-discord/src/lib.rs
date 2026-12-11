//! `ostrakon-discord` — Discord support for ostrakon.
//!
//! * [`model`] — strict (`deny_unknown_fields`, exhaustive enums) types used to
//!   *validate* captured data and report gaps, plus lenient views used to
//!   operate on it. Operation never depends on strict parsing succeeding:
//!   raw bytes are always captured.
//! * [`client`] — a single-flight, conservatively paced HTTP client that obeys
//!   Discord's rate-limit headers and trips circuit breakers early.
//! * [`capture`] — pipelines that turn API responses into format records.
//! * [`profile`] — the `discord-v1` platform profile (volatile URL params).

pub mod capture;
pub mod client;
pub mod model;
pub mod profile;
pub mod snowflake;

pub use snowflake::Snowflake;

/// Discord REST API version used.
pub const API_VERSION: u32 = 10;
