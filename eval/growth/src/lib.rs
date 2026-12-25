//! Measures with real models whether an agent with `plugins/growth` learns from its user. Each measure belongs to one of the
//! criteria marked M in `spec/NEXT_PHASE.md`. The user is a script, and code checks the results wherever it can.
//!
//! It never starts or stops a model. It talks to a server that is there already.

pub mod agent;
pub mod check;
pub mod data;
pub mod judge;
pub mod measures;
pub mod model;
pub mod python;
pub mod run;
pub mod style;
pub mod task;
pub mod world;

/// An error is a sentence for whoever runs the program. It stops the run, and the same command goes on with it.
pub type Res<T> = Result<T, String>;

/// Adds what was being done to an error.
pub(crate) fn at<E: std::fmt::Display>(what: impl std::fmt::Display) -> impl FnOnce(E) -> String {
    move |e| format!("{what}: {e}")
}

/// A number that is the same for the same text on every computer and with every version.
pub fn number(text: &str) -> u64 {
    let h = text.bytes().fold(0xcbf2_9ce4_8422_2325, |h: u64, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    // Texts that differ only in their last letter would give numbers of a similar size without this.
    let h = (h ^ (h >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let h = (h ^ (h >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}
