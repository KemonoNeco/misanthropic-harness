//! The address of a server that the user runs. It never holds the password, since it stands among the arguments of the program,
//! in a file that remembers it, and in what the user is told.

use crate::{Database, Error, Place};
use std::fmt;
use tokio_postgres::config::Host;
use tokio_postgres::Config;

/// Such as `postgresql://me@localhost:5432/misan`.
#[derive(Clone, Debug)]
pub struct Address(String);

/// Two ways to write the same place are the same.
impl PartialEq for Address {
    fn eq(&self, other: &Address) -> bool {
        self.parts() == other.parts()
    }
}

impl Address {
    /// Whether this is meant as an address, and not as the name of a folder. Also one that is written wrong, since it can hold a
    /// password, which must not become the name of a folder.
    pub fn is_meant(text: &str) -> bool {
        let text = text.trim().to_lowercase();
        let begins = |s: &&str| text.starts_with(&format!("{s}:")) || (text.starts_with(*s) && text.contains("//"));
        // Such as `me:password@localhost`. A plain path that has these signs begins in another way.
        let is_path = text.starts_with(['/', '.', '~', '\\']) || matches!(text.as_bytes(), [d, b':', b'/' | b'\\', ..] if d.is_ascii_alphabetic());
        let names_user = !is_path && text.rsplit_once('@').is_some_and(|(user, _)| user.contains(':'));
        text.contains("://") || text.contains("password=") || ["postgresql", "postgres"].iter().any(|s| begins(&s)) || names_user
    }

    /// No error repeats any of it.
    pub fn read(text: &str) -> Result<Address, Error> {
        let (text, wrong) = (text.trim(), |why: &str| Err(Error::Other(why.into())));
        const LIKE: &str = "It looks like postgresql://me@localhost:5432/misan";
        if !["postgresql://", "postgres://"].iter().any(|s| text.starts_with(s)) || text.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return wrong(&format!("The address of the database can't be read. {LIKE}"));
        }
        let Ok(config) = text.parse::<Config>() else {
            return wrong(&format!("The address of the database can't be read. {LIKE}, without a password."));
        };
        // Also where a sign is wrong, so that it counts as the name of the user or of the database.
        if config.get_password().is_some() || text.to_lowercase().contains("password=") || config.get_user().is_some_and(|u| u.contains(':')) {
            return wrong("The address of the database has a password in it, which others could read there. Leave it out, put the password \
                          into an environment variable, and name that variable.");
        }
        if config.get_hosts().len() != 1 || config.get_ports().len() > 1 || config.get_hostaddrs().len() > 1 {
            return wrong(&format!("The address of the database has to name one server. {LIKE}"));
        }
        if config.get_user().is_none_or(str::is_empty) {
            return wrong(&format!("The address of the database has to name a user. {LIKE}"));
        }
        Place::named(text)?;
        Ok(Address(text.into()))
    }

    /// The database there. With a password, the server has to ask for it in a way that doesn't tell it to whoever listens there.
    pub fn place(&self, password: Option<&str>) -> Result<Place, Error> {
        let mut place = Place::named(&self.0)?;
        if let (Some(config), Some(password)) = (&mut place.named, password) {
            if !matches!(config.get_hosts(), [Host::Tcp(_)]) {
                let why = "No password is sent through a socket, since anyone can listen there while the server doesn't run. Name it by \
                           localhost and its port, or name no variable for a password.";
                return Err(Error::Other(why.into()));
            }
            config.password(password);
        }
        Ok(place)
    }

    /// The host, the port, the user and the database. Nothing if it can't be read, which [`Address::read`] rules out.
    fn parts(&self) -> Option<(String, u16, Option<String>, Option<String>)> {
        let c = self.0.parse::<Config>().ok()?;
        let host = match c.get_hosts() {
            // By whatever name, this computer has one server at a port.
            [Host::Tcp(_)] => "localhost".into(),
            other => format!("{other:?}"),
        };
        let port = c.get_ports().first().copied().unwrap_or(5432);
        Some((host, port, c.get_user().map(String::from), c.get_dbname().or(c.get_user()).map(String::from)))
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Place {
    /// Whether anything was ever set up in this database. Makes nothing.
    pub fn is_set_up(&self) -> Result<bool, Error> {
        let there = Database::on(self.clone()).look(|w| w.rows("SELECT to_regclass('misan.versions') IS NOT NULL", &[]))?;
        Ok(there.first().is_some_and(|r| r.get(0)))
    }

    /// The port on this computer that it is reached at, if it is reached by one.
    pub(crate) fn port(&self) -> Option<u16> {
        match (&self.server, &self.named) {
            (Some(s), _) => s.port(),
            (_, Some(c)) if matches!(c.get_hosts(), [Host::Tcp(_)]) => Some(c.get_ports().first().copied().unwrap_or(5432)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_holds_no_password_and_no_error_repeats_one() {
        for right in ["postgresql://me@localhost:5432/misan", " postgres://me@127.0.0.1/misan ", "postgresql://me@[::1]:1", "postgresql://me@localhost"] {
            assert_eq!(Address::read(right).unwrap().to_string(), right.trim());
        }
        for (wrong, says) in [
            ("postgresql://me:zebra-9@localhost/misan", "has a password in it"),
            ("postgresql://me@localhost/misan?password=zebra-9", "has a password in it"),
            ("postgresql://me:zebra-9@localhost:port/misan", "can't be read"),
            ("postgresql:/me:zebra-9@localhost/misan", "can't be read"),
            ("PostgreSQL://me:zebra-9@localhost/misan", "can't be read"),
            ("mysql://me:zebra-9@localhost/misan", "can't be read"),
            ("host=localhost user=me password=zebra-9", "can't be read"),
            ("postgresql://me@localhost/a\nb", "can't be read"),
            ("postgresql://me@db.example/misan", "has to be on this computer"),
            ("postgresql://me@192.168.0.7/misan", "has to be on this computer"),
            ("postgresql://me@localhost/misan?hostaddr=192.168.0.7", "has to be on this computer"),
            ("postgresql://me@localhost,db.example/misan", "one server"),
            ("postgresql://localhost/misan", "name a user"),
            ("postgresql:///misan", "one server"),
            ("postgresql://me@localhost/misan&password=zebra-9", "has a password in it"),
            ("postgresql://me%3Azebra-9@localhost/misan", "has a password in it"),
            ("postgresql//me:zebra-9@localhost/misan", "can't be read"),
            ("me:zebra-9@localhost:5432/misan", "can't be read"),
            ("me:ze/bra-9@localhost:5432/misan", "can't be read"),
        ] {
            assert!(Address::is_meant(wrong), "{wrong}");
            let e = Address::read(wrong).unwrap_err().to_string();
            assert!(e.contains(says) && !e.contains("zebra"), "{wrong}: {e}");
        }
        // The same place in other words, so that what is known of it isn't forgotten.
        let same = |a: &str, b: &str| Address::read(a).unwrap() == Address::read(b).unwrap();
        assert!(same("postgresql://me@localhost:5432/me", "postgres://me@127.0.0.1") && same("postgresql://me@[::1]/x", "postgresql://me@localhost/x"));
        assert!(!same("postgresql://me@localhost/a", "postgresql://me@localhost/b") && !same("postgresql://me@localhost:1", "postgresql://me@localhost:2"));
        assert!(["/home/me/db", "db", "C:\\db", "postgresql", "./a:b", "./a:b@c", "/x/a:b@c", "D:\\a@b", "me@home"].iter().all(|f| !Address::is_meant(f)));
    }
}
