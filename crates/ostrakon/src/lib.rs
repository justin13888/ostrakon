//! ostrakon — archive your Discord account for a lifetime, then delete selectively.
//!
//! The binary is a thin shell over [`engine`]; [`cli`] and [`tui`] are two
//! front ends to the same operations.

pub mod cli;
pub mod engine;
pub mod token;
pub mod tui;
