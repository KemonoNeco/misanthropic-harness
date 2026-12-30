//! The service with which the assistant searches the web. Without one, it has no tool for that. The user sets it in `search.json` in
//! the home, as [`misan_plugin_search::settings`] shows. Only conversations can search, but no work in the background.

pub use misan_plugin_search::settings::{read, FILE};
pub use misan_plugin_search::Service;
