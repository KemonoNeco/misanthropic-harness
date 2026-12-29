//! Remembers what the user said about local models only, for the next start and for new conversations. A saved conversation has it
//! by itself, but the program already asks the service something before it looks at any.

use misan_harness::local::Reach;
use std::io;
use std::path::{Path, PathBuf};

/// The file for it in the folder with the data. An agent must not change it in silence.
pub fn file(data: &Path) -> PathBuf {
    data.join("local_only.json")
}

/// What holds now: what the user says at this start, which is kept, or else what they said last.
pub fn remembered(data: &Path, said: Option<Reach>) -> io::Result<Option<Reach>> {
    let file = file(data);
    if let Some(said) = said {
        std::fs::create_dir_all(data)?;
        std::fs::write(&file, serde_json::to_vec(&said)?)?;
        return Ok(Some(said));
    }
    // One that can't be read could have held the switch, so it is no reason to go on without.
    let unread = |e: String| io::Error::other(format!("{} can't be read: {e}. Say again with --local-only what it is to be.", file.display()));
    match std::fs::read(&file) {
        Ok(text) => serde_json::from_slice(&text).map(Some).map_err(|e| unread(e.to_string())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(unread(e.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_user_said_about_local_models_only_lasts_until_they_say_something_else() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        assert_eq!(remembered(&data, None).unwrap(), None);
        for said in ["on", "box:80", "off"].map(|t| Some(t.parse::<Reach>().unwrap())) {
            assert_eq!(remembered(&data, said.clone()).unwrap(), said);
            assert_eq!(remembered(&data, None).unwrap(), said);
        }
        for damaged in ["", "{", r#"{"local_only":["*"]}"#] {
            std::fs::write(file(&data), damaged).unwrap();
            assert!(remembered(&data, None).unwrap_err().to_string().contains("--local-only"), "{damaged}");
        }
        assert_eq!(remembered(&data, Some(Reach::Anywhere)).unwrap(), Some(Reach::Anywhere));
    }
}
