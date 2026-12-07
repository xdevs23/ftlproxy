// SPDX-License-Identifier: GPL-3.0-only

use std::io;
use std::os::fd::OwnedFd;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};

use ftlproxy_async_fd::RegisteredFd;
use ftlproxy_wire::{HEADER_LEN, OutOfMemory, frame_len};
use rustix::net::sockopt::set_socket_keepalive;
use rustix::net::{RecvFlags, SendFlags, Shutdown, recv, send, shutdown};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufWriter, ReadBuf};
use tokio::net::{TcpStream, UnixStream};
use tokio::sync::{mpsc, oneshot};
use tokio::task::{self, JoinHandle};
use vsock::VsockStream;

use crate::address::{Address, TcpAddress};

pub(crate) type Reading = Box<dyn AsyncRead + Send + Unpin>;
pub(crate) type Writing = Box<dyn AsyncWrite + Send + Unpin>;

pub(crate) struct Connection {
    pub(crate) reading: Reading,
    pub(crate) writing: Writing,
}

impl Connection {
    pub(crate) fn tcp(stream: TcpStream) -> io::Result<Connection> {
        stream.set_nodelay(true)?;
        set_socket_keepalive(&stream, true)?;
        let (reading, writing) = stream.into_split();
        Ok(Connection {
            reading: Box::new(reading),
            writing: Box::new(writing),
        })
    }

    pub(crate) fn unix(stream: UnixStream) -> Connection {
        let (reading, writing) = stream.into_split();
        Connection {
            reading: Box::new(reading),
            writing: Box::new(writing),
        }
    }

    pub(crate) fn vsock(nonblocking: OwnedFd) -> io::Result<Connection> {
        let stream = Arc::new(RegisteredFd::register(nonblocking)?);
        Ok(Connection {
            reading: Box::new(VsockReading(stream.clone())),
            writing: Box::new(VsockWriting(stream)),
        })
    }
}

impl Address {
    pub(crate) async fn connect(&self) -> io::Result<Connection> {
        match self {
            Address::Vsock { cid, port } => {
                let (cid, port) = (*cid, *port);
                let stream = task::spawn_blocking(move || {
                    let stream = VsockStream::connect_with_cid_port(cid, port)?;
                    stream.set_nonblocking(true)?;
                    io::Result::Ok(OwnedFd::from(stream))
                })
                .await??;
                Connection::vsock(stream)
            }
            Address::Tcp(TcpAddress::Socket(address)) => {
                Connection::tcp(TcpStream::connect(address).await?)
            }
            Address::Tcp(TcpAddress::Host { host, port }) => {
                Connection::tcp(TcpStream::connect((host.as_str(), *port)).await?)
            }
            Address::Unix(path) => Ok(Connection::unix(UnixStream::connect(path).await?)),
        }
    }
}

struct VsockReading(Arc<RegisteredFd>);

struct VsockWriting(Arc<RegisteredFd>);

impl AsyncRead for VsockReading {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        loop {
            let mut ready = ready!(self.0.poll_read_ready(cx))?;
            let unfilled = buf.initialize_unfilled();
            if let Ok(read) = ready.try_io(|fd| Ok(recv(fd, &mut *unfilled, RecvFlags::empty())?)) {
                let (read, _) = read?;
                buf.advance(read);
                return Poll::Ready(Ok(()));
            }
        }
    }
}

impl AsyncWrite for VsockWriting {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        loop {
            let mut ready = ready!(self.0.poll_write_ready(cx))?;
            if let Ok(written) = ready.try_io(|fd| Ok(send(fd, bytes, SendFlags::NOSIGNAL)?)) {
                return Poll::Ready(written);
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(shutdown(&*self.0, Shutdown::Write)?))
    }
}

pub(crate) async fn read_frame(reading: &mut Reading) -> io::Result<Option<Vec<u8>>> {
    let mut header = [0; HEADER_LEN];
    let first = reading.read(&mut header).await?;
    if first == 0 {
        return Ok(None);
    }
    let rest = reading.read_exact(&mut header[first..]).await?;
    debug_assert_eq!(first + rest, HEADER_LEN, "read_exact fills every byte");
    let len = frame_len(&header).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
    let payload = u64::try_from(len - HEADER_LEN).map_err(io::Error::other)?;
    let mut frame = header.to_vec();
    let mut unread = (&mut *reading).take(payload);
    while unread.limit() > 0 {
        if unread.read_buf(&mut frame).await? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }
    Ok(Some(frame))
}

type Frame = Result<Vec<u8>, OutOfMemory>;

#[derive(Clone)]
pub(crate) struct Frames(mpsc::Sender<Frame>);

pub(crate) struct FinishWriting(oneshot::Sender<()>);

pub(crate) struct Writer {
    pub(crate) frames: Frames,
    pub(crate) finish: FinishWriting,
    pub(crate) written: JoinHandle<io::Result<()>>,
}

impl Writer {
    /// Hands each frame to the writer task one at a time, so that a producer waits while the
    /// stream takes no more bytes.
    pub(crate) fn spawn(writing: Writing) -> Writer {
        let (frames, queued) = mpsc::channel(1);
        let (finish, finished) = oneshot::channel();
        Writer {
            frames: Frames(frames),
            finish: FinishWriting(finish),
            written: task::spawn(write_frames(writing, queued, finished)),
        }
    }
}

impl Frames {
    pub(crate) async fn queue(
        &self,
        encode: impl FnOnce(&mut Vec<u8>) -> Result<(), OutOfMemory>,
    ) -> Result<(), WriterEnded> {
        let room = self.0.reserve().await.map_err(|_| WriterEnded)?;
        room.send(encoded(encode));
        Ok(())
    }

    /// Blocks until the writer has room for the frame, so it must not run on a worker of the
    /// runtime.
    pub(crate) fn queue_blocking(
        &self,
        encode: impl FnOnce(&mut Vec<u8>) -> Result<(), OutOfMemory>,
    ) -> Result<(), WriterEnded> {
        self.0
            .blocking_send(encoded(encode))
            .map_err(|_| WriterEnded)
    }
}

fn encoded(encode: impl FnOnce(&mut Vec<u8>) -> Result<(), OutOfMemory>) -> Frame {
    let mut frame = Vec::new();
    encode(&mut frame).map(|()| frame)
}

impl FinishWriting {
    pub(crate) fn finish(self) {
        match self.0.send(()) {
            Ok(()) | Err(()) => {}
        }
    }
}

#[derive(Debug)]
pub(crate) struct WriterEnded;

async fn write_frames(
    writing: Writing,
    queued: mpsc::Receiver<Frame>,
    finished: oneshot::Receiver<()>,
) -> io::Result<()> {
    let mut out = BufWriter::new(writing);
    let written = write_bursts(&mut out, queued, finished).await;
    let shut = out.into_inner().shutdown().await;
    written.and(shut)
}

async fn write_bursts(
    out: &mut BufWriter<Writing>,
    mut queued: mpsc::Receiver<Frame>,
    mut finished: oneshot::Receiver<()>,
) -> io::Result<()> {
    loop {
        let frame = tokio::select! {
            biased;
            frame = queued.recv() => frame,
            _ = &mut finished => None,
        };
        let Some(frame) = frame else {
            return Ok(());
        };
        out.write_all(&frame.map_err(out_of_memory)?).await?;
        while let Ok(frame) = queued.try_recv() {
            out.write_all(&frame.map_err(out_of_memory)?).await?;
        }
        out.flush().await?;
    }
}

fn out_of_memory(_: OutOfMemory) -> io::Error {
    io::ErrorKind::OutOfMemory.into()
}

#[cfg(test)]
mod tests;
