//! Passes the connections of a container without a network to the gate, over the input and output of a small program in there.

use futures::future::BoxFuture;
use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, WriteHalf};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

/// The program for the container.
pub(crate) const PROGRAM: &str = include_str!("relay.py");
/// Where it listens.
pub(crate) const PORT: u16 = 3128;

const OPEN: u8 = 0;
const DATA: u8 = 1;
const END: u8 = 2;
const GONE: u8 = 3;
/// What comes from the container can be anything, so both have a limit.
const FRAME: usize = 64 * 1024;
const LINES: usize = 64;

/// Answers one connection.
pub(crate) type Serve = dyn Fn(DuplexStream) -> BoxFuture<'static, ()> + Send + Sync;

fn frame(number: u32, kind: u8, data: &[u8]) -> Vec<u8> {
    let mut all = number.to_be_bytes().to_vec();
    all.push(kind);
    all.extend((data.len() as u32).to_be_bytes());
    all.extend(data);
    all
}

async fn next(from: &mut (impl AsyncRead + Unpin)) -> io::Result<(u32, u8, Vec<u8>)> {
    let (number, kind, len) = (from.read_u32().await?, from.read_u8().await?, from.read_u32().await? as usize);
    if len > FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "a frame is too large"));
    }
    let mut data = vec![0; len];
    from.read_exact(&mut data).await?;
    Ok((number, kind, data))
}

/// Waits until the program in the container listens. What it returns then serves the connections until the program ends or it is dropped.
pub(crate) async fn start<R, W>(mut from: R, to: W, serve: Arc<Serve>) -> Result<BoxFuture<'static, ()>, String>
where
    R: AsyncRead + Send + Unpin + 'static,
    W: AsyncWrite + Send + Unpin + 'static,
{
    match next(&mut from).await {
        Ok((0, OPEN, _)) => {}
        _ => return Err("the way out of the container did not open. The image needs python3 for it".into()),
    }
    Ok(Box::pin(async move {
        // Ends with whatever goes wrong. Commands then find that nothing answers any more.
        let _ = pass(from, to, serve).await;
    }))
}

async fn pass(mut from: impl AsyncRead + Unpin, mut to: impl AsyncWrite + Unpin, serve: Arc<Serve>) -> io::Result<()> {
    let (tell, mut said) = mpsc::channel::<Vec<u8>>(16);
    let write = async {
        while let Some(frame) = said.recv().await {
            to.write_all(&frame).await?;
            to.flush().await?;
        }
        Ok::<(), io::Error>(())
    };
    let read = async {
        // All of them end with this.
        let mut work = JoinSet::new();
        let mut lines: HashMap<u32, WriteHalf<DuplexStream>> = HashMap::new();
        loop {
            let (number, kind, data) = next(&mut from).await?;
            while work.try_join_next().is_some() {}
            match kind {
                OPEN if work.len() < LINES * 2 && !lines.contains_key(&number) => {
                    let (ours, theirs) = tokio::io::duplex(FRAME);
                    let (mut out, back) = tokio::io::split(ours);
                    lines.insert(number, back);
                    work.spawn(serve(theirs));
                    let tell = tell.clone();
                    work.spawn(async move {
                        let mut data = vec![0; FRAME / 2];
                        while let Ok(n @ 1..) = out.read(&mut data).await {
                            if tell.send(frame(number, DATA, &data[..n])).await.is_err() {
                                return;
                            }
                        }
                        let _ = tell.send(frame(number, END, &[])).await;
                    });
                }
                OPEN => {
                    let _ = tell.send(frame(number, GONE, &[])).await;
                }
                DATA => {
                    if let Some(line) = lines.get_mut(&number) {
                        // The other side may have ended it already.
                        if line.write_all(&data).await.is_err() {
                            lines.remove(&number);
                        }
                    }
                }
                _ => {
                    if let Some(mut line) = lines.remove(&number) {
                        let _ = line.shutdown().await;
                    }
                }
            }
        }
        #[allow(unreachable_code)]
        Ok::<(), io::Error>(())
    };
    tokio::select! { r = write => r, r = read => r }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What comes from the container is not to be trusted, whatever program sends it.
    #[tokio::test]
    async fn each_line_gets_its_own_answer_and_nonsense_ends_it() {
        let (ours, theirs) = tokio::io::duplex(1 << 20);
        let (from, to) = tokio::io::split(theirs);
        let (mut read, mut write) = tokio::io::split(ours);
        let serve: Arc<Serve> = Arc::new(|mut line| {
            Box::pin(async move {
                let mut said = vec![];
                let _ = line.read_to_end(&mut said).await;
                said.reverse();
                let _ = line.write_all(&said).await;
            })
        });
        write.write_all(&frame(0, OPEN, &[])).await.unwrap();
        let work = tokio::spawn(start(from, to, serve).await.unwrap());
        for all in [frame(1, OPEN, &[]), frame(2, OPEN, &[]), frame(9, DATA, b"nobody"), frame(1, DATA, b"ab"), frame(2, DATA, b"xy"), frame(1, DATA, b"c"), frame(2, END, &[]), frame(1, END, &[])] {
            write.write_all(&all).await.unwrap();
        }
        let mut got: HashMap<u32, Vec<u8>> = HashMap::new();
        let mut ended = 0;
        while ended < 2 {
            let (number, kind, data) = next(&mut read).await.unwrap();
            got.entry(number).or_default().extend(data);
            ended += u32::from(kind == END);
        }
        assert_eq!((got[&1].as_slice(), got[&2].as_slice()), (&b"cba"[..], &b"yx"[..]));
        write.write_all(&[0, 0, 0, 1, DATA, 0xff, 0xff, 0xff, 0xff]).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(5), work).await.expect("a frame of 4 GB was waited for").unwrap();
    }
}
