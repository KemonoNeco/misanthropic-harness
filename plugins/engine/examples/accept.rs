//! Writes the saved plans and the page about the settings again, after a change to a list of settings or to the planner. Look
//! at what changed in them before you commit it.

#[path = "../tests/saved/mod.rs"]
#[allow(dead_code)]
mod saved;

fn main() -> std::io::Result<()> {
    for (path, text) in saved::files() {
        std::fs::write(&path, text)?;
        println!("{}", path.display());
    }
    Ok(())
}
