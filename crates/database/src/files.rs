//! The program files of PostgreSQL: one version, fetched once and checked against the sum that is written here.

use crate::Error;
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;
use tar::Unpacked;

const VERSION: &str = "18.7.0";
const FROM: &str = "https://github.com/theseus-rs/postgresql-binaries/releases/download";
/// The umask for the folders of the program files. All may look into them.
pub(crate) const OPEN: &str = "022";
/// How long to wait for the next piece of the download.
const PAUSE: Duration = Duration::from_secs(60);

/// The build for this system, with its SHA-256.
fn build() -> Option<(&'static str, &'static str)> {
    let arm = cfg!(target_arch = "aarch64");
    if !arm && !cfg!(target_arch = "x86_64") {
        return None;
    }
    Some(match (std::env::consts::OS, arm) {
        ("windows", false) => ("x86_64-pc-windows-msvc", "6e054adb854dbed1f78f9933a1c65737d85a47d2446ce0e9b5f055fb3794fe5c"),
        ("windows", true) => ("aarch64-pc-windows-msvc", "6226f348f07bd6d9b9928aab53ce3c694fde769633ebd805488866949adc562f"),
        ("linux", false) => ("x86_64-unknown-linux-gnu", "53ca01952cb581145e4fb16b6b3b675da345a82879f350707b9f65863a0642f4"),
        ("linux", true) => ("aarch64-unknown-linux-gnu", "6fcf45163aa044fe58597885b0e27c4b1614c53ad088d4d0ebbbfdf5df510eaf"),
        ("macos", false) => ("x86_64-apple-darwin", "9cd649259d6bf4af60a235e772c83853df215b63f4c1967c2eed7f9376aefb89"),
        ("macos", true) => ("aarch64-apple-darwin", "86456c0ed99d2466524eaa074db6580cf7d748b91042e252c83eaca9a9d216e7"),
        _ => return None,
    })
}

/// The name of the folder with the program files.
pub(crate) fn name() -> String {
    format!("postgresql-{VERSION}")
}

/// The program files in this folder, if they are there.
pub(crate) fn there(folder: &Path) -> Option<PathBuf> {
    Some(folder.join(name())).filter(|f| can_be_used(f))
}

/// The folder with the program files, inside this one. Fetches them if they are not there. Without a network, the user can put
/// the archive into the folder themselves. Whoever calls this makes sure that only one program does so at a time.
pub(crate) fn get(folder: &Path, tell: &dyn Fn(&str)) -> Result<PathBuf, Error> {
    if let Some(there) = there(folder) {
        return Ok(there);
    }
    let files = folder.join(name());
    let none = || Error::Other(format!("There is no PostgreSQL for this system ({}). Name a server.", std::env::consts::OS));
    let (target, sum) = build().ok_or_else(none)?;
    let name = format!("{}-{target}.tar.gz", name());
    let archive = match std::fs::read(folder.join(&name)) {
        Ok(there) => there,
        Err(_) => {
            let address = format!("{FROM}/{VERSION}/{name}");
            tell(&format!("Fetching PostgreSQL {VERSION} once, from {address}"));
            fetch(address.clone()).map_err(|e| {
                let by_hand = format!("Without a network, put {name} into {} yourself.", folder.display());
                Error::Other(format!("PostgreSQL can't be fetched from {address}: {e}. {by_hand}"))
            })?
        }
    };
    let is: String = Sha256::digest(&archive).iter().map(|b| format!("{b:02x}")).collect();
    if is != sum {
        return Err(Error::Other(format!("{name} is not what it should be. Its SHA-256 is {is}, not {sum}.")));
    }
    tell("Unpacking PostgreSQL");
    let unpacked = folder.join("unpacking");
    let done = unpack(&archive, &unpacked).and_then(|()| {
        if files.is_dir() {
            std::fs::remove_dir_all(&files)?;
        }
        moved(&unpacked, &files)
    });
    let _ = std::fs::remove_dir_all(&unpacked);
    done.map_err(|e| Error::Other(format!("PostgreSQL can't be unpacked in {}: {e}", folder.display())))?;
    Ok(files)
}

/// If root unpacked them, the server runs as another user, who has to get to them. An earlier version left them closed if root had
/// a strict umask.
fn can_be_used(files: &Path) -> bool {
    #[cfg(unix)]
    if let Ok(of) = std::fs::metadata(files) {
        use std::os::unix::fs::MetadataExt;
        return of.is_dir() && (of.uid() != 0 || of.mode() & 0o005 == 0o005);
    }
    files.is_dir()
}

/// Makes this folder and the missing ones around it, with this umask, whatever that of our own program is. Another program does
/// it, since giving them their rights afterwards could follow a link that somebody put there in between.
pub(crate) fn make(folder: &Path, umask: &str) -> io::Result<()> {
    if !cfg!(unix) {
        return std::fs::create_dir_all(folder);
    }
    let mut c = Command::new("sh");
    c.args(["-c", "umask \"$1\" && exec mkdir -p \"$2\"", "sh", umask]).arg(folder);
    let done = c.stdin(Stdio::null()).output()?;
    if done.status.success() { Ok(()) } else { Err(io::Error::other(String::from_utf8_lossy(&done.stderr).trim())) }
}

fn fetch(address: String) -> Result<Vec<u8>, String> {
    let all = async move {
        let client = reqwest::Client::builder().connect_timeout(PAUSE).read_timeout(PAUSE).build()?;
        Ok(client.get(address).send().await?.error_for_status()?.bytes().await?.to_vec())
    };
    let run = || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().map_err(|e| e.to_string())?;
        runtime.block_on(all).map_err(|e: reqwest::Error| {
            let why = std::iter::successors(Some(&e as &dyn std::error::Error), |e| e.source());
            why.map(|e| e.to_string()).collect::<Vec<_>>().join(": ")
        })
    };
    // In a thread, since whoever calls may be async and have a runtime already.
    std::thread::scope(|s| s.spawn(run).join()).unwrap_or_else(|_| Err("the download broke off".into()))
}

/// Without the outermost folder, and without what the server doesn't need: headers, and tools in folders beside the programs. All
/// of it is on the disk afterwards. Else, a power cut soon after the folder got its name would leave it with empty files.
fn unpack(archive: &[u8], to: &Path) -> io::Result<()> {
    let _ = std::fs::remove_dir_all(to);
    make(to, OPEN)?;
    for entry in tar::Archive::new(GzDecoder::new(archive)).entries()? {
        let mut entry = entry?;
        let path: PathBuf = entry.path()?.components().skip(1).collect();
        if !path.components().all(|c| matches!(c, Component::Normal(_))) {
            return Err(io::Error::other(format!("{} leads out of the folder", path.display())));
        }
        let is_file = !entry.header().entry_type().is_dir();
        let skip = path.starts_with("include") || (path.starts_with("bin") && path.components().count() > 2);
        if !is_file || skip {
            continue;
        }
        let place = to.join(&path);
        let around = place.parent().unwrap_or(to);
        if !around.is_dir() {
            make(around, OPEN)?;
        }
        if entry.header().entry_type().is_hard_link() {
            // Its target is named from the outermost folder on.
            let from: PathBuf = entry.link_name()?.unwrap_or_default().components().skip(1).collect();
            let (mut from, mut copy) = (File::open(to.join(from))?, File::create(place)?);
            io::copy(&mut from, &mut copy)?;
            copy.set_permissions(from.metadata()?.permissions())?;
            copy.sync_all()?;
        } else if let Unpacked::File(file) = entry.unpack(place)? {
            file.sync_all()?;
        }
    }
    Ok(())
}

/// A virus scanner on Windows holds new files for a moment, so this is tried again.
pub(crate) fn moved(from: &Path, to: &Path) -> io::Result<()> {
    let mut left = 100;
    loop {
        match std::fs::rename(from, to) {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied && left > 0 => left -= 1,
            done => return done,
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_archive_that_is_not_the_right_one_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (target, _) = build().unwrap();
        std::fs::write(dir.path().join(format!("postgresql-{VERSION}-{target}.tar.gz")), "something else").unwrap();
        let e = get(dir.path(), &|_| {}).unwrap_err().to_string();
        assert!(e.contains("not what it should be"), "{e}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    const STRICT: &str = "MISAN_TEST_STRICT";

    /// Runs this test again as another program, with a umask as root has it on hardened systems.
    #[cfg(unix)]
    fn strictly(test: &str) {
        let mut c = Command::new("sh");
        c.args(["-c", "umask 077 && exec \"$@\"", "sh"]).arg(std::env::current_exe().unwrap()).env(STRICT, "1");
        let done = c.args(["--exact", &format!("files::tests::{test}")]).output().unwrap();
        let said = String::from_utf8_lossy(&done.stdout);
        assert!(done.status.success() && said.contains("1 passed"), "{said}{}", String::from_utf8_lossy(&done.stderr));
    }

    #[test]
    #[cfg(unix)]
    fn others_can_enter_the_folders_whatever_the_umask_is() {
        use std::os::unix::fs::PermissionsExt;
        if std::env::var_os(STRICT).is_none() {
            strictly("others_can_enter_the_folders_whatever_the_umask_is");
        }
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(vec![], Default::default()));
        for (path, mode) in [("pg/bin/postgres", 0o755), ("pg/share/zone/Asia/Tokyo", 0o644)] {
            let mut head = tar::Header::new_gnu();
            head.set_size(3);
            head.set_mode(mode);
            tar.append_data(&mut head, path, &b"abc"[..]).unwrap();
        }
        let mut link = tar::Header::new_gnu();
        link.set_entry_type(tar::EntryType::Link);
        link.set_size(0);
        tar.append_link(&mut link, "pg/share/zone/Japan", "pg/share/zone/Asia/Tokyo").unwrap();
        let archive = tar.into_inner().unwrap().finish().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let to = dir.path().join("unpacking");
        unpack(&archive, &to).unwrap();
        let rights = |path: &str| std::fs::metadata(to.join(path)).unwrap().permissions().mode() & 0o777;
        for folder in ["", "bin", "share", "share/zone", "share/zone/Asia"] {
            assert_eq!(rights(folder), 0o755, "{folder}");
        }
        let files = ["bin/postgres", "share/zone/Asia/Tokyo", "share/zone/Japan"].map(rights);
        assert_eq!(files, [0o755, 0o644, 0o644]);
    }

    /// An earlier version left them so.
    #[test]
    #[cfg(unix)]
    fn program_files_of_root_that_nobody_else_can_enter_are_unpacked_anew() {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let files = dir.path().join(format!("postgresql-{VERSION}"));
        std::fs::DirBuilder::new().mode(0o700).create(&files).unwrap();
        if std::fs::metadata(&files).unwrap().uid() != 0 {
            // Then the server runs as this user too.
            assert_eq!(get(dir.path(), &|_| {}).unwrap(), files);
            return;
        }
        // Not the real one, so this shows only that it is looked at.
        let (target, _) = build().unwrap();
        std::fs::write(dir.path().join(format!("postgresql-{VERSION}-{target}.tar.gz")), "something else").unwrap();
        let e = get(dir.path(), &|_| {}).unwrap_err().to_string();
        assert!(e.contains("not what it should be"), "{e}");
        std::fs::set_permissions(&files, PermissionsExt::from_mode(0o755)).unwrap();
        assert_eq!(get(dir.path(), &|_| {}).unwrap(), files);
    }
}
