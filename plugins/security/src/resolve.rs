//! Asks the user's own resolver where a name leads and what is written about it.

use crate::targets::is_name;
use futures::future::BoxFuture;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::time::timeout;

const WAIT: Duration = Duration::from_secs(5);

/// The kinds of records that a test looks at.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    A,
    Aaaa,
    Cname,
    Mx,
    Txt,
    Ns,
    Caa,
}

impl Kind {
    pub const ALL: [Kind; 7] = [Kind::A, Kind::Aaaa, Kind::Cname, Kind::Mx, Kind::Txt, Kind::Ns, Kind::Caa];

    fn number(self) -> u16 {
        match self {
            Kind::A => 1,
            Kind::Ns => 2,
            Kind::Cname => 5,
            Kind::Mx => 15,
            Kind::Txt => 16,
            Kind::Aaaa => 28,
            Kind::Caa => 257,
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&format!("{self:?}").to_uppercase())
    }
}

pub trait Resolver: Send + Sync {
    /// Where a name leads now.
    fn addresses<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Vec<IpAddr>, String>>;
    /// The records of one kind. None of them is no error.
    fn records<'a>(&'a self, name: &'a str, kind: Kind) -> BoxFuture<'a, Result<Vec<String>, String>>;
}

/// The one that this computer uses.
#[derive(Clone, Debug, Default)]
pub struct System {
    servers: Vec<SocketAddr>,
}

impl System {
    /// Where the servers can't be found out, as on Windows, there are no records, only addresses. Then [`System::at`] names one.
    pub fn new() -> System {
        let text = if cfg!(unix) { std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default() } else { String::new() };
        let servers = text.lines().filter_map(|l| l.trim().strip_prefix("nameserver")?.trim().parse::<IpAddr>().ok());
        System { servers: servers.map(|a| SocketAddr::new(a, 53)).collect() }
    }

    /// Asks this server for records.
    pub fn at(server: SocketAddr) -> System {
        System { servers: vec![server] }
    }

    async fn ask(&self, name: &str, kind: Kind) -> Result<Vec<String>, String> {
        if !is_name(name) {
            return Err(format!("{name:?} is no name"));
        }
        let mut why = "it is not known which resolver this computer uses".to_string();
        for server in &self.servers {
            match asked(*server, name, kind).await {
                Ok(found) => return Ok(found),
                Err(e) => why = e,
            }
        }
        Err(why)
    }
}

impl Resolver for System {
    fn addresses<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Vec<IpAddr>, String>> {
        Box::pin(async move {
            // As every program here would, with the file of hosts.
            let found = timeout(WAIT * 2, tokio::net::lookup_host((name, 0))).await.map_err(|_| "the resolver doesn't answer".to_string())?;
            Ok(found.map_err(|e| e.to_string())?.map(|a| a.ip()).collect())
        })
    }

    fn records<'a>(&'a self, name: &'a str, kind: Kind) -> BoxFuture<'a, Result<Vec<String>, String>> {
        Box::pin(self.ask(name, kind))
    }
}

async fn asked(server: SocketAddr, name: &str, kind: Kind) -> Result<Vec<String>, String> {
    let id = u16::from_str_radix(&misan_database::random()[..4], 16).unwrap_or(0x5a17);
    let question = question(id, name, kind);
    let failed = |e: std::io::Error| format!("the resolver {server} can't be asked: {e}");
    let late = |_| format!("the resolver {server} doesn't answer");
    let short = async {
        let socket = UdpSocket::bind(if server.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }).await?;
        socket.connect(server).await?;
        socket.send(&question).await?;
        let mut all = vec![0; 4096];
        loop {
            let n = socket.recv(&mut all).await?;
            // An answer to something else is not ours.
            if n >= 12 && all[..2] == question[..2] {
                all.truncate(n);
                return Ok(all);
            }
        }
    };
    let answer = timeout(WAIT, short).await.map_err(late)?.map_err(failed)?;
    // One that did not fit is asked for again by TCP.
    if answer[2] & 2 == 0 {
        return read(&answer, &question, kind);
    }
    let long = async {
        let mut line = TcpStream::connect(server).await?;
        let mut all = (question.len() as u16).to_be_bytes().to_vec();
        all.extend(&question);
        line.write_all(&all).await?;
        let mut answer = vec![0; line.read_u16().await? as usize];
        line.read_exact(&mut answer).await?;
        Ok(answer)
    };
    read(&timeout(WAIT, long).await.map_err(late)?.map_err(failed)?, &question, kind)
}

fn question(id: u16, name: &str, kind: Kind) -> Vec<u8> {
    let mut q = id.to_be_bytes().to_vec();
    // One question, and the server should do the whole work.
    q.extend([1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.split('.') {
        q.push(label.len() as u8);
        q.extend(label.bytes());
    }
    q.push(0);
    q.extend(kind.number().to_be_bytes());
    q.extend([0, 1]);
    q
}

fn number(m: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*m.get(at)?, *m.get(at + 1)?]))
}

/// The name that starts here, and where it ends. A part of it can lie further up in the message.
fn name_at(m: &[u8], mut at: usize) -> Option<(String, usize)> {
    let (mut name, mut end) = (String::new(), None);
    for _ in 0..128 {
        match *m.get(at)? {
            0 => return Some((if name.is_empty() { ".".into() } else { name }, end.unwrap_or(at + 1))),
            n @ 1..=63 => {
                if !name.is_empty() {
                    name.push('.');
                }
                name += &String::from_utf8_lossy(m.get(at + 1..at + 1 + n as usize)?);
                at += 1 + n as usize;
            }
            n @ 192.. => {
                end = end.or(Some(at + 2));
                at = (n as usize & 63) << 8 | *m.get(at + 1)? as usize;
            }
            _ => return None,
        }
    }
    None
}

fn read(m: &[u8], question: &[u8], kind: Kind) -> Result<Vec<String>, String> {
    // The server repeats the question, if in other letters.
    let same = m.get(12..question.len()).is_some_and(|q| q.eq_ignore_ascii_case(&question[12..]));
    if m.len() < 12 || m[2] & 128 == 0 || !same {
        return Err("the answer of the resolver makes no sense".into());
    }
    match m[3] & 15 {
        // There is no such name.
        0 | 3 => {}
        n => return Err(format!("the resolver refused or failed, with the code {n}")),
    }
    records(m, question.len(), kind).ok_or_else(|| "the answer of the resolver is damaged".into())
}

fn records(m: &[u8], mut at: usize, kind: Kind) -> Option<Vec<String>> {
    let mut found = vec![];
    for _ in 0..number(m, 6)? {
        at = name_at(m, at)?.1;
        let (is, len) = (number(m, at)?, number(m, at + 8)? as usize);
        let from = at + 10;
        let data = m.get(from..from + len)?;
        at = from + len;
        // A name that stands for another one brings that along too.
        if is == kind.number() {
            found.push(text(m, from, data, kind)?);
        }
    }
    found.sort();
    Some(found)
}

fn text(m: &[u8], from: usize, data: &[u8], kind: Kind) -> Option<String> {
    Some(match kind {
        Kind::A => Ipv4Addr::from(<[u8; 4]>::try_from(data).ok()?).to_string(),
        Kind::Aaaa => Ipv6Addr::from(<[u8; 16]>::try_from(data).ok()?).to_string(),
        Kind::Cname | Kind::Ns => name_at(m, from)?.0,
        Kind::Mx => format!("{} {}", number(m, from)?, name_at(m, from + 2)?.0),
        Kind::Txt => {
            let (mut all, mut left) = (vec![], data);
            while let Some((n, rest)) = left.split_first() {
                all.extend(rest.get(..*n as usize)?);
                left = &rest[*n as usize..];
            }
            String::from_utf8_lossy(&all).into_owned()
        }
        Kind::Caa => {
            let n = *data.get(1)? as usize;
            let (tag, value) = (data.get(2..2 + n)?, data.get(2 + n..)?);
            format!("{} {} \"{}\"", data[0], String::from_utf8_lossy(tag), String::from_utf8_lossy(value))
        }
    })
}
