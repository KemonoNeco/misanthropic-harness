//! A server that the user runs, by its address.

use misan_database::testing::{self, Own};
use misan_database::{Address, Database, Error};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::mpsc::channel;
use std::time::Duration;

const PASSWORD: &str = "Zebra-7-stripes";

#[test]
fn a_server_of_the_user_is_used_with_a_password_from_elsewhere() {
    let own = Own::new("named");
    let address = Address::read(&own.of_user("ann", PASSWORD)).unwrap();
    let place = address.place(Some(PASSWORD)).unwrap();
    assert!(!place.is_set_up().unwrap(), "asking makes nothing");
    assert!(!place.is_set_up().unwrap());
    let db = Database::open(place.clone()).unwrap();
    db.migrate("test", &["CREATE TABLE things(name TEXT)"]).unwrap();
    db.work(|w| w.run("INSERT INTO things VALUES('a')", &[])).unwrap();
    assert!(place.is_set_up().unwrap() && db.hold("x").unwrap().is_some());
    assert!(!testing::whole(&place).contains(PASSWORD) && testing::whole(&place).contains("things"));
    // Not named, or wrong.
    for (password, says) in [(None, "password"), (Some("Zebra-8-spots"), "password authentication failed")] {
        let Err(Error::Away(why)) = Database::open(address.place(password).unwrap()).map(|_| ()) else { panic!("{password:?} did") };
        assert!(why.contains(says) && !why.contains("Zebra"), "{why}");
    }
}

/// Anyone can listen on its port while it doesn't run.
#[test]
fn whoever_listens_in_its_place_does_not_get_the_password() {
    // Asks for the password itself, and wants none. Each as PostgreSQL says it.
    for (code, is_told) in [(3, "keeps it secret"), (0, "keeps it secret")] {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("postgresql://ann@localhost:{}/misan", l.local_addr().unwrap().port());
        let (tell, hear) = channel();
        std::thread::spawn(move || {
            for mut c in l.incoming().flatten() {
                c.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                let mut got = vec![0; 4096];
                let n = c.read(&mut got).unwrap();
                c.write_all(&[b'R', 0, 0, 0, 8, 0, 0, 0, code]).unwrap();
                let more = c.read(&mut got[n..]).unwrap_or(0);
                let _ = tell.send(String::from_utf8_lossy(&got[..n + more]).into_owned());
            }
        });
        let e = Address::read(&address).unwrap().place(Some(PASSWORD)).unwrap().is_set_up().unwrap_err().to_string();
        assert!(e.contains(is_told) && !e.contains(PASSWORD), "{e}");
        let got = hear.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(got.contains("ann") && !got.contains(PASSWORD), "{got:?}");
    }
}

/// Nor by a socket, which anyone can put into a folder like /tmp.
#[cfg(unix)]
#[test]
fn no_password_goes_through_a_socket() {
    let dir = tempfile::tempdir().unwrap();
    let l = std::os::unix::net::UnixListener::bind(dir.path().join(".s.PGSQL.5432")).unwrap();
    l.set_nonblocking(true).unwrap();
    let folder = dir.path().to_str().unwrap().replace('/', "%2F");
    let address = Address::read(&format!("postgresql://ann@{folder}/misan")).unwrap();
    let e = address.place(Some(PASSWORD)).map(|_| ()).unwrap_err().to_string();
    assert!(e.contains("localhost") && !e.contains(PASSWORD) && l.accept().is_err(), "{e}");
    assert!(address.place(None).is_ok());
}
