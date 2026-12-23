//! The base harness. It works with any language model: everything here speaks one internal message format, and
//! `model` holds the connections that translate it.
//!
//! Every tool call takes one path: model, core loop, `guard`, tool, result. A tool only runs with a [`guard::Job`],
//! and only the guard makes those, after the proven rule check in `misan-gate` has let the call through.
//!
//! Features beyond the base are plugins, see [`plugin`].

pub mod agent;
pub mod effects;
pub mod guard;
pub mod model;
pub mod plugin;
pub mod record;
mod schema;
pub mod secrets;
pub mod session;
pub mod settings;
pub mod tools;

/// Compiles the example in the README.
#[cfg(doctest)]
#[doc = include_str!("../../../README.md")]
struct Readme;
