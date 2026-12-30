//! Where output goes that is too long for the model, or that comes while the agent does something else.

use crate::env::Hidden;
use crate::settings::display;
use misan_gate::XOrigin;
use std::fs::File;
use std::io::{self, Write as _};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use tempfile::TempDir;

/// The largest output file.
pub(super) const FILE_BYTES: usize = 50_000_000;
/// Every folder for output has this at the start of its name, or lies in one of this name.
pub(crate) const NAME: &str = "misan-output";
/// Files with text by others begin with this.
pub(super) const OUTSIDE: &str = "outside";
/// And those with text by a connector with this.
const CONNECTOR: &str = "outside-connector";

/// The output files of a session. Without a fixed place, they are in a temporary folder for this session only. It is made
/// when it is first needed, and removed when the session and its commands have ended.
#[derive(Clone, Default)]
pub struct Folder(Arc<Inner>);

#[derive(Default)]
struct Inner {
    fixed: Option<PathBuf>,
    temporary: Mutex<Option<TempDir>>,
}

/// Makes a folder that only this user can look into.
pub(crate) fn private_folder(path: &Path) -> io::Result<()> {
    let mut folder = std::fs::DirBuilder::new();
    folder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
    folder.create(path)
}

/// The same for a file. On Windows, it has the rights of its folder.
pub(crate) fn private_file(path: &Path) -> io::Result<File> {
    let mut file = std::fs::OpenOptions::new();
    file.create_new(true).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut file, 0o600);
    file.open(path)
}

impl Folder {
    /// Files that stay after the session, in a folder of their own in this one.
    pub(crate) fn lasting(store: &Path, session: &str) -> Folder {
        Folder(Arc::new(Inner { fixed: Some(store.join(NAME).join(session)), ..Inner::default() }))
    }

    /// Makes a file whose name begins with these words.
    pub(super) fn file(&self, name: &str) -> io::Result<(PathBuf, File)> {
        let mut temporary = self.0.temporary.lock().unwrap_or_else(PoisonError::into_inner);
        let folder = if let Some(fixed) = &self.0.fixed {
            private_folder(fixed)?;
            fixed.clone()
        } else {
            // A clean-up of temporary files may have removed it in a long session.
            if temporary.as_ref().is_none_or(|d| !d.path().is_dir()) {
                let mut new = tempfile::Builder::new();
                let prefix = format!("{NAME}-");
                new.prefix(&prefix).rand_bytes(20);
                // On Windows, the temporary folder already belongs to the user alone.
                #[cfg(unix)]
                new.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
                *temporary = Some(new.tempdir()?);
            }
            temporary.as_ref().ok_or(io::ErrorKind::NotFound)?.path().into()
        };
        for n in 1.. {
            let path = folder.join(if n == 1 { format!("{name}.txt") } else { format!("{name}-{n}.txt") });
            match private_file(&path) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                file => return Ok((path, file?)),
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    pub(crate) fn has_connector(&self) -> bool {
        let temporary = self.0.temporary.lock().unwrap_or_else(PoisonError::into_inner);
        let folder = self.0.fixed.clone().or_else(|| temporary.as_ref().map(|d| d.path().into()));
        folder.is_some_and(|f| is_of_connector(&f))
    }

    /// The same folder for a tool that hides these keys in what it keeps.
    /// Whether the folder lies in this one, so that a search there goes through what others said too.
    pub(crate) fn is_below(&self, path: &Path) -> bool {
        let temporary = self.0.temporary.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map(|d| d.path().to_path_buf());
        self.0.fixed.clone().or(temporary).and_then(|f| f.canonicalize().ok()).is_some_and(|f| f != path && f.starts_with(path))
    }

    pub(crate) fn keeper(&self, hidden: &Hidden) -> Keeper {
        Keeper(self.clone(), hidden.clone())
    }

    /// Keeps a text of which the model only gets a part, and says for the model where the rest is.
    /// `less` says what the text is and why there was more, if it was not all there to keep.
    fn keep(&self, text: &str, name: &str, less: Option<(&str, &str)>) -> String {
        let part = super::cut(text, FILE_BYTES);
        let written = self.file(name).and_then(|(path, mut file)| {
            file.write_all(part.as_bytes())?;
            Ok(path)
        });
        match (written, less) {
            (Ok(path), Some((what, why))) if part.len() == text.len() => {
                format!("The file {} holds only {what}, {} bytes, since {why}. Read or Grep it there.", display(&path), text.len())
            }
            (Ok(path), None) if part.len() == text.len() => whole(&path, text.len()),
            (Ok(path), _) => format!("The first {} of its {} bytes are in {}. Read or Grep them there.", part.len(), text.len(), display(&path)),
            (Err(e), _) => format!("The rest is lost, since it could not be saved: {e}."),
        }
    }
}

/// Saves what is too long for the model, without keys in it.
#[derive(Clone)]
pub struct Keeper(Folder, Hidden);

impl Keeper {
    /// Keeps a text of which the model only gets a part, and says for the model where the rest is. `outside` says that
    /// others wrote it.
    pub fn keep(&self, text: &str, outside: bool) -> String {
        self.0.keep(&self.1.hide(text.into()), if outside { OUTSIDE } else { "output" }, None)
    }

    /// The same for what a connector gave.
    pub(super) fn keep_of_connector(&self, text: &str) -> String {
        self.0.keep(&self.1.hide(text.into()), CONNECTOR, None)
    }

    /// The same for what a script gave back, some of it words `by` others. `lost` says that it printed more than was kept.
    pub(super) fn keep_printed(&self, text: &str, by: Option<XOrigin>, lost: bool) -> String {
        let name = by.map_or("output", |by| if matches!(by, XOrigin::Connector) { CONNECTOR } else { OUTSIDE });
        let less = lost.then_some(("a part", "the script printed too much"));
        self.0.keep(&self.1.hide(text.into()), name, less)
    }

    /// The same for a text of which the end was never loaded, so that its file is not taken for the whole.
    pub(super) fn keep_loaded(&self, text: &str) -> String {
        self.0.keep(&self.1.hide(text.into()), OUTSIDE, Some(("what was loaded", "the server sent more than that")))
    }
}

/// Says where a text is as a whole.
pub(super) fn whole(path: &Path, bytes: usize) -> String {
    format!("The whole text, {bytes} bytes, is in {}. Read or Grep it there.", display(path))
}

fn name_of<'a>(c: &Component<'a>) -> &'a str {
    c.as_os_str().to_str().unwrap_or("")
}

/// Whether a path leads to the output of a command or tool.
pub(crate) fn is_output(path: &str) -> bool {
    Path::new(path).components().any(|c| name_of(&c).starts_with(NAME))
}

/// Whether a file there, or anything in a folder there, may hold text by others.
pub(crate) fn is_outside(path: &Path) -> bool {
    let is_own = path.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(".txt") && !n.starts_with(OUTSIDE));
    is_output(&path.to_string_lossy()) && !is_own
}

/// Whether a file there, or anything in a folder there, may hold what a connector gave.
pub(crate) fn is_of_connector(path: &Path) -> bool {
    let is_one = |p: &Path| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with(CONNECTOR));
    let list = std::fs::read_dir(path).into_iter().flatten().flatten();
    is_outside(path) && (is_one(path) || list.map(|e| e.path()).any(|p| is_one(&p) || is_of_connector(&p)))
}

/// The same for whatever a command names, if this is the folder of the session. One that names none of the files could read
/// all of them.
pub(crate) fn names_connector(command: &str, folder: &Folder) -> bool {
    names_outside(command) && (command.contains(CONNECTOR) || (!command.contains(".txt") || command.contains('*')) && folder.has_connector())
}

/// The same as [`is_outside`] for whatever a command names.
pub(crate) fn names_outside(command: &str) -> bool {
    command.contains(NAME) && (command.contains(OUTSIDE) || command.contains('*') || !command.contains(".txt"))
}
