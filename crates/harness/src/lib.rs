//! A barebones base harness, made to be built on. It works with any language model: everything here speaks one internal
//! message format, and `model` holds the connections that translate it.
//!
//! Every tool call takes one path: model, core loop, `guard`, tool, result. A tool only runs with a [`guard::Job`],
//! and only the guard makes those, after the proven rule check in `misan-gate` has let the call through.
//!
//! To add features without changing the base, see [`plugin`].

pub mod agent;
mod compact;
pub mod decisions;
pub mod effects;
pub mod env;
pub mod evidence;
mod facts;
pub mod features;
pub mod git;
pub mod guard;
pub mod loops;
pub mod layers;
mod history;
pub mod local;
mod memory;
pub mod model;
mod origin;
pub mod place;
pub mod plugin;
pub mod record;
pub mod requests;
mod reads;
mod schema;
pub mod retry;
pub mod review;
pub mod named;
pub mod secrets;
pub mod session;
pub mod settings;
pub mod steer;
pub mod store;
pub mod talk;
pub mod tools;
pub mod used;
pub mod wire;

/// Compiles the example in the README.
#[cfg(doctest)]
#[doc = include_str!("../../../README.md")]
struct Readme;
