//! `ostrakon-format` — the ostrakon archive format.
//!
//! An ostrakon repository is a directory of immutable, sealed **bundles** of
//! JSON Lines **records** (Zstandard-compressed segments) plus a
//! content-addressed **blob** store. The normative specification is
//! `docs/FORMAT.md`, embedded here as [`FORMAT_SPEC`] and copied into every
//! repository so archives describe themselves.
//!
//! This crate knows nothing about any platform: platform-specific behaviour
//! (which values are volatile for fingerprinting) is injected through
//! [`fingerprint::Normalizer`].

pub mod blob;
pub mod bundle;
pub mod envelope;
pub mod error;
pub mod fingerprint;
pub mod manifest;
pub mod repo;
pub mod segment;
pub mod sha;

pub use error::Error;
pub use error::Result;

/// The normative format specification, copied into each repository as `FORMAT.md`.
pub const FORMAT_SPEC: &str = include_str!("../../../docs/FORMAT.md");

/// The repository/bundle format version this crate writes.
pub const FORMAT_VERSION: u32 = 1;

/// The record envelope version this crate writes.
pub const ENVELOPE_VERSION: u32 = 1;
