//! Discord data models.
//!
//! [`strict`] mirrors the documented API exhaustively and rejects anything it
//! does not know (`deny_unknown_fields`, exhaustive enums, flag masks). It is
//! used only to *validate* captured records and report [`gaps::Gap`]s; the
//! raw bytes are archived regardless. [`view`] holds lenient projections the
//! tool operates on, so a new Discord field never stops archiving or deletion.

pub mod deletability;
pub mod gaps;
pub mod permissions;
pub mod strict;
pub mod view;
