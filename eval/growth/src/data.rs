//! Reads the data files, which are built into the program, so that they fit its numbers.

use serde::de::DeserializeOwned;

/// Reads one of them. They are part of the program, so a mistake in one is a mistake in the program.
pub fn read<T: DeserializeOwned>(text: &str) -> T {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("A data file is wrong: {e}"))
}

/// Reads `data/<name>.json`.
#[macro_export]
macro_rules! data {
    ($name:literal) => {
        $crate::data::read(include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/data/", $name, ".json")))
    };
}
