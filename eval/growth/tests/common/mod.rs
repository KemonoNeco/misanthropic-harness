//! What the tests of whole measures share.

use std::path::PathBuf;

/// A folder for results and worlds. If the tests run as root, the servers in it run as another user, who has to get through.
pub fn folder() -> tempfile::TempDir {
    let mut new = tempfile::Builder::new();
    #[cfg(unix)]
    new.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o711));
    new.tempdir().unwrap()
}

/// The program files of PostgreSQL are fetched once, by the first test that needs them.
pub fn programs() -> PathBuf {
    misan_database::testing::folder()
}
