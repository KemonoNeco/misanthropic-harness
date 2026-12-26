//! Lets the owner turn the model off and on from Discord, and change to another one. The bot itself stays connected, or it could
//! not hear that it is to go on. Whatever runs the models looks at the files that this writes, and stops or starts them.

use std::io;
use std::path::PathBuf;

#[derive(Default)]
pub struct Switch {
    /// The model is off as long as this file is there, so it lasts over a restart. Without it there is no `!off`.
    pub off: Option<PathBuf>,
    /// Holds the name of the model in use. Without it there is no `!model`.
    pub picked: Option<PathBuf>,
    /// The names to choose from.
    pub models: Vec<String>,
}

impl Switch {
    pub fn is_on(&self) -> bool {
        !self.off.as_ref().is_some_and(|f| f.exists())
    }

    pub fn turn(&self, on: bool) -> io::Result<()> {
        let Some(file) = &self.off else { return Ok(()) };
        if !on {
            return std::fs::write(file, "The owner turned the model off. Without this file, it is on.\n");
        }
        match std::fs::remove_file(file) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// The model in use, if it is one of those to choose from.
    pub fn model(&self) -> Option<&str> {
        let name = std::fs::read_to_string(self.picked.as_ref()?).ok()?;
        self.known(name.trim())
    }

    pub fn known(&self, name: &str) -> Option<&str> {
        self.models.iter().find(|m| m.eq_ignore_ascii_case(name)).map(String::as_str)
    }

    pub fn pick(&self, name: &str) -> io::Result<()> {
        let Some(file) = &self.picked else { return Ok(()) };
        // In one go, so that nobody reads half a name.
        let new = file.with_extension("new");
        std::fs::write(&new, name)?;
        std::fs::rename(new, file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_stays_as_it_was_left() {
        let dir = tempfile::tempdir().unwrap();
        let new = || Switch { off: Some(dir.path().join("off")), ..Switch::default() };
        let s = new();
        assert!(s.is_on());
        s.turn(true).unwrap();
        s.turn(false).unwrap();
        s.turn(false).unwrap();
        assert!(!s.is_on() && !new().is_on());
        s.turn(true).unwrap();
        assert!(s.is_on());
    }

    #[test]
    fn only_a_model_that_is_there_is_in_use() {
        let dir = tempfile::tempdir().unwrap();
        let s = Switch { picked: Some(dir.path().join("model.txt")), models: vec!["heretic".into(), "swift".into()], ..Switch::default() };
        assert_eq!(s.model(), None);
        s.pick("swift").unwrap();
        s.pick(s.known("Heretic").unwrap()).unwrap();
        assert_eq!(s.model(), Some("heretic"));
        assert_eq!(s.known("../x"), None);
        s.pick("gone").unwrap();
        assert_eq!(s.model(), None);
    }
}
