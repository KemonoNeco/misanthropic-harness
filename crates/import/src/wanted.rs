//! Where the user wants the database of their sessions: in a folder, with a server of the program, or on a server that they run.
//! Both are remembered with the sessions. The password of such a server never is, only the name of the variable that holds it.

use crate::{beside, has_data, WHERE};
use misan_database::{real, Address, Place, Server};
use misan_harness::env::is_variable;
use misan_harness::settings::display;
use std::fmt;
use std::io::{self, Error, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// This file in the folder of the sessions has the variables with passwords, one in a line.
const VARIABLES: &str = "database-variables";

/// What the options say about it.
#[derive(Clone, Debug, Default)]
pub enum Wanted {
    /// Nothing, so it is where it was last, or beside the sessions.
    #[default]
    Last,
    Folder(PathBuf),
    /// On this server. A program also gets this if it was there last.
    Named(Named),
}

/// A server that the user runs, with the password that it needs.
#[derive(Clone)]
pub struct Named {
    address: Address,
    /// The variable that holds the password.
    variable: Option<String>,
    password: Option<String>,
    /// The user named it at this start, so it may be a new one.
    is_said: bool,
}

impl Wanted {
    /// Reads what the user said with `--database` and `--database-password-env`, and else where the database of these sessions was
    /// last. **It takes the variable with the password out of the environment**, so that no command gets it. So call it before
    /// there are other threads. No error repeats what was said, since a password can be in there by mistake.
    pub fn take(sessions: &Path, database: Option<&str>, variable: Option<&str>) -> io::Result<Wanted> {
        let wrong = |why: &str| Error::new(ErrorKind::InvalidInput, why);
        let sessions = real(sessions)?;
        // Those of earlier servers too, which the user may still have in their environment, and nobody else knows what they hold.
        let earlier = variables(&sessions)?;
        let taken = || earlier.iter().map(String::as_str).chain(variable).for_each(|v| std::env::remove_var(v));
        if variable.is_some_and(|v| !is_variable(v)) {
            return Err(wrong("--database-password-env has to be only the name of the variable that holds the password."));
        }
        let before = match noted(&sessions)? {
            Some(Note::Server(address, variable)) => Some((address, variable)),
            _ => None,
        };
        let (address, variable) = match (database, before) {
            (Some(said), before) if Address::is_meant(said) => {
                let address = Address::read(said).map_err(|e| wrong(&format!("{e} --help says more, at --database and --database-password-env.")))?;
                // Said again, it needs no more than the first time.
                let known = before.filter(|(b, _)| *b == address).and_then(|(_, v)| v);
                (address, variable.map(String::from).or(known))
            }
            (None, Some((address, known))) => (address, variable.map(String::from).or(known)),
            _ if variable.is_some() => return Err(wrong("--database-password-env is for a server of your own, so name its address with --database.")),
            (Some(folder), _) => {
                taken();
                return Ok(Wanted::Folder(folder.into()));
            }
            (None, None) => {
                taken();
                return Ok(Wanted::Last);
            }
        };
        let password = variable.as_ref().and_then(|v| std::env::var(v).ok()).filter(|p| !p.is_empty());
        variable.iter().for_each(|v| std::env::remove_var(v));
        taken();
        Ok(Wanted::Named(Named { address, variable, password, is_said: database.is_some() }))
    }

    /// The variable with the password and the password itself, to hide it in whatever is shown or saved.
    pub fn secret(&self) -> Option<(&str, &str)> {
        match self {
            Wanted::Named(n) => n.variable.as_deref().zip(n.password.as_deref()),
            _ => None,
        }
    }
}

impl From<Option<&Path>> for Wanted {
    fn from(folder: Option<&Path>) -> Wanted {
        folder.map_or(Wanted::Last, |f| Wanted::Folder(f.into()))
    }
}

/// Without the password.
impl fmt::Debug for Named {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}", self.address)
    }
}

impl Named {
    /// The same as if the user had named it now. For a program that looks by itself whether it is the right one, and whether it is empty.
    pub fn as_said(&self) -> Named {
        Named { is_said: true, ..self.clone() }
    }

    fn place(&self) -> io::Result<Place> {
        if self.password.is_none() && self.variable.is_some() {
            // Only its name, since that of a variable that isn't there can be the password itself.
            let why = format!("The variable that --database-password-env named for the database at {} is not set.", self.address);
            return Err(Error::new(ErrorKind::NotFound, why));
        }
        self.address.place(self.password.as_deref()).map_err(Error::from)
    }
}

/// Where the database is.
#[derive(Clone, Debug)]
pub enum At {
    Folder(PathBuf),
    Server(Named),
}

impl PartialEq for At {
    fn eq(&self, other: &At) -> bool {
        match (self, other) {
            (At::Folder(a), At::Folder(b)) => a == b,
            (At::Server(a), At::Server(b)) => a.address == b.address,
            _ => false,
        }
    }
}

impl fmt::Display for At {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            At::Folder(folder) => f.write_str(&display(folder)),
            At::Server(n) => write!(f, "{}", n.address),
        }
    }
}

impl At {
    /// Whether it was there last, and is empty now. If the server can't be asked, that is said when it is needed.
    pub(crate) fn is_gone(&self) -> bool {
        match self {
            At::Folder(f) => !has_data(f),
            At::Server(n) => !n.is_said && self.is_set_up().is_ok_and(|is| !is),
        }
    }

    /// The folder, if it is one with a server of the program.
    pub fn folder(&self) -> Option<&Path> {
        match self {
            At::Folder(f) => Some(f),
            At::Server(_) => None,
        }
    }

    /// Whether a database was set up there. Makes nothing. A server is asked, and an error if it can't be.
    pub fn is_set_up(&self) -> io::Result<bool> {
        match self {
            At::Folder(f) => Ok(has_data(f)),
            At::Server(n) => n.place()?.is_set_up().map_err(|e| self.of(e.into())),
        }
    }

    /// The database there. Starts the server if it is ours.
    pub(crate) fn place(&self, tell: &dyn Fn(&str)) -> io::Result<Place> {
        match self {
            At::Folder(f) => Ok(Place::own(Arc::new(Server::start(f, tell)?))),
            At::Server(n) => n.place(),
        }
    }

    /// An error of this database. That of a server says which one it is about, and that no other folder would help.
    pub(crate) fn of(&self, e: Error) -> Error {
        match self {
            At::Folder(_) => e,
            At::Server(n) => {
                let hint = " Name the variable with its password with --database-password-env.";
                let hint = if n.password.is_none() && e.to_string().contains("password") { hint } else { "" };
                let kind = if e.kind() == ErrorKind::Other { ErrorKind::PermissionDenied } else { e.kind() };
                Error::new(kind, format!("{e} (at {}){hint}", n.address))
            }
        }
    }
}

/// The variables that ever held a password of a database of these sessions.
fn variables(sessions: &Path) -> io::Result<Vec<String>> {
    match std::fs::read_to_string(sessions.join(VARIABLES)) {
        Ok(text) => Ok(text.lines().filter(|v| is_variable(v)).map(String::from).collect()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e),
    }
}

/// Adds the one of this place to them.
pub(crate) fn remember_variable(sessions: &Path, at: &At) -> io::Result<()> {
    let At::Server(Named { variable: Some(variable), .. }) = at else { return Ok(()) };
    if variables(sessions)?.contains(variable) {
        return Ok(());
    }
    // In a line of its own, whatever stands before it.
    let mut file = std::fs::File::options().create(true).append(true).open(sessions.join(VARIABLES))?;
    file.write_all(format!("\n{variable}\n").as_bytes())?;
    file.sync_all()
}

/// What an error may repeat of an option that nobody knows. After a `=`, or without two dashes, it can be an address or a password.
pub fn option_name(given: &str) -> &str {
    match given.split_once('=') {
        Some((name, _)) if name.starts_with('-') => name,
        None if given.starts_with('-') || !Address::is_meant(given) => given,
        _ => "like that",
    }
}

/// What is noted beside the sessions.
pub(crate) enum Note {
    Folder(PathBuf),
    /// With the variable for its password.
    Server(Address, Option<String>),
}

/// Where the database of these sessions was last, if that is noted. They are named by their real path.
pub(crate) fn noted(sessions: &Path) -> io::Result<Option<Note>> {
    let text = match std::fs::read_to_string(sessions.join(WHERE)) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !Address::is_meant(&text) {
        return real(&sessions.parent().unwrap_or(sessions).join(text)).map(|f| Some(Note::Folder(f)));
    }
    let (address, variable) = text.split_once('\n').map_or((&*text, None), |(a, v)| (a, Some(v.trim())));
    let file = sessions.join(WHERE);
    let wrong = |e: &dyn fmt::Display| Error::new(ErrorKind::InvalidInput, format!("{}: {e}", display(&file)));
    let variable = variable.filter(|v| !v.is_empty());
    if variable.is_some_and(|v| !is_variable(v)) {
        return Err(wrong(&"The name of the variable for the password can't be read."));
    }
    Ok(Some(Note::Server(Address::read(address).map_err(|e| wrong(&e))?, variable.map(String::from))))
}

/// The text for that. Nothing if the name of a folder isn't plain text.
pub(crate) fn note(at: &At, around: &Path) -> Option<String> {
    match at {
        At::Folder(f) if f.parent() == Some(around) => f.strip_prefix(around).unwrap_or(f).to_str().map(String::from),
        At::Folder(f) => f.to_str().map(String::from),
        At::Server(n) => Some(n.variable.iter().fold(n.address.to_string(), |text, v| format!("{text}\n{v}"))),
    }
}

/// Where the database of these sessions was last, if there was one. A server comes without its password.
pub(crate) fn lies_in(sessions: &Path) -> io::Result<Option<At>> {
    Ok(match noted(sessions)? {
        Some(Note::Folder(f)) => Some(At::Folder(f)),
        Some(Note::Server(address, variable)) => Some(At::Server(Named { address, variable, password: None, is_said: false })),
        // Also one that broke off before it was noted.
        None => beside(sessions).ok().filter(|b| has_data(b)).map(At::Folder),
    })
}
