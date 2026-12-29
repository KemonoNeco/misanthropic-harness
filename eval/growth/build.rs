//! Gives the program a mark of the code that it measures, so that results of different versions are not mixed.

use std::path::{Path, PathBuf};

/// What an agent does here depends on these. The version of the crates stays the same while they are being written.
const MEASURED: [&str; 9] = [
    "../../plugins/growth/Cargo.toml",
    "../../plugins/growth/src",
    "../../crates/harness/Cargo.toml",
    "../../crates/harness/src",
    "../../crates/gate/Cargo.toml",
    "../../crates/gate/src",
    "../../crates/database/Cargo.toml",
    "../../crates/database/src",
    "Cargo.lock",
];

fn main() {
    MEASURED.iter().for_each(|p| println!("cargo::rerun-if-changed={p}"));
    println!("cargo::rerun-if-changed=build.rs");
    println!("cargo::rustc-env=MISAN_MEASURED={}", mark(&MEASURED.map(Path::new)));
}

/// Changes with the text and the place of each file.
pub fn mark(places: &[&Path]) -> String {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    let mut add = |bytes: &[u8]| bytes.iter().for_each(|b| h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3));
    for (n, place) in places.iter().enumerate() {
        for file in files(place) {
            let name = file.strip_prefix(place).unwrap_or(&file).to_string_lossy().replace('\\', "/");
            add(format!("\n{n}/{name}\n").as_bytes());
            // Git can give the files other line ends on another computer.
            let text = std::fs::read(&file).unwrap_or_else(|e| panic!("{}: {e}", file.display()));
            add(&text.into_iter().filter(|b| *b != b'\r').collect::<Vec<_>>());
        }
    }
    format!("{h:016x}")
}

/// The files there, always in the same order.
fn files(place: &Path) -> Vec<PathBuf> {
    if !place.is_dir() {
        return vec![place.into()];
    }
    let inside = std::fs::read_dir(place).unwrap_or_else(|e| panic!("{}: {e}", place.display()));
    let mut inside: Vec<_> = inside.map(|e| e.expect("a folder that can be read").path()).collect();
    inside.sort();
    inside.iter().flat_map(|p| files(p)).collect()
}
