//! The rule check: the one place that decides whether a tool call may run.
//!
//! `tool_rules` is spec/tool_rules.rs itself, not a copy. `cargo verus verify` proves that `Monitor::admit` lets a call
//! through exactly when that spec permits it. A call can only be run with the `Permit` that `admit` returns. Nobody else can
//! make one:
//!
//! ```compile_fail,E0451
//! fn made_up(call: misan_gate::XCall) -> misan_gate::Permit {
//!     misan_gate::Permit { call }
//! }
//! ```

#[allow(unused_imports, dead_code, unused_variables)]
#[path = "../../../spec/tool_rules.rs"]
pub mod tool_rules;

mod check;
mod vocab;

pub use check::{Class, Monitor, Permit, Rule, Refusal};
pub use vocab::{XCall, XEffect, XFact, XFile, XOrigin, XTool};
