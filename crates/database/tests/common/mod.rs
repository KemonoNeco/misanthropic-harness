//! A line that breaks at the worst moment.
#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// As it goes over the line. A step also begins with the word COMMITTED.
pub const COMMIT: &str = "COMMIT\0";

/// Stands between a program and the server. Once the program sends what `swallow` says, the server still gets it, but its answer
/// doesn't come back, and the program's line is gone. The server isn't told, as when a network breaks.
pub struct Between {
    pub port: u16,
    pub swallow: Arc<Mutex<Option<&'static str>>>,
    /// Lets no new line through.
    pub closed: Arc<AtomicBool>,
    /// Lets new lines wait.
    pub paused: Arc<AtomicBool>,
}

impl Between {
    pub fn new(to: u16) -> Between {
        let door = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = door.local_addr().unwrap().port();
        let (swallow, closed, paused) = (Arc::new(Mutex::new(None)), Arc::<AtomicBool>::default(), Arc::<AtomicBool>::default());
        let (what, shut, pause) = (swallow.clone(), closed.clone(), paused.clone());
        std::thread::spawn(move || {
            for program in door.incoming().map_while(Result::ok) {
                while pause.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                if !shut.load(Ordering::SeqCst) {
                    pass_on(program, TcpStream::connect(("127.0.0.1", to)).unwrap(), what.clone());
                }
            }
        });
        Between { port, swallow, closed, paused }
    }

    pub fn swallow(&self, what: &'static str) {
        *self.swallow.lock().unwrap() = Some(what);
    }
}

fn pass_on(program: TcpStream, server: TcpStream, swallow: Arc<Mutex<Option<&'static str>>>) {
    let gone = Arc::new(AtomicBool::new(false));
    let (mut from, mut to, is_gone) = (program.try_clone().unwrap(), server.try_clone().unwrap(), gone.clone());
    std::thread::spawn(move || {
        let mut piece = vec![0; 1 << 16];
        while let Some(n) = from.read(&mut piece).ok().filter(|n| *n > 0) {
            let mut what = swallow.lock().unwrap();
            if what.is_some_and(|w| piece[..n].windows(w.len()).any(|p| p == w.as_bytes())) {
                *what = None;
                is_gone.store(true, Ordering::SeqCst);
            }
            let _ = to.write_all(&piece[..n]);
        }
        if !is_gone.load(Ordering::SeqCst) {
            let _ = to.shutdown(Shutdown::Both);
        }
    });
    let (mut from, mut to) = (server, program);
    std::thread::spawn(move || {
        let mut piece = vec![0; 1 << 16];
        while let Some(n) = from.read(&mut piece).ok().filter(|n| *n > 0) {
            if gone.load(Ordering::SeqCst) || to.write_all(&piece[..n]).is_err() {
                let _ = to.shutdown(Shutdown::Both);
            }
        }
        let _ = to.shutdown(Shutdown::Both);
    });
}
