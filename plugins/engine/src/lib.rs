//! Chooses the settings of the model server on this computer, says why, measures them, and undoes what it changed. The work
//! that makes a model fast stays in the server.
//!
//! [`plan`] works out settings and [`tune`] finds faster ones. Both only compute, and know no server by name. What a server has
//! to offer stands in its file in [`servers`]. [`bench`] and [`lab`] measure, [`home`] keeps the files, and [`engine`] puts it all
//! together for the program `misan-engine`. [`Engine`] is the plugin that keeps an agent away from all of it.

pub mod room;
pub mod bench;
pub mod cli;
pub mod computer;
pub mod engine;
pub mod gguf;
pub mod home;
pub mod lab;
pub mod plan;
pub mod servers;
pub mod tune;

mod guard;

pub use guard::Engine;
