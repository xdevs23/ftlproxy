// SPDX-License-Identifier: GPL-3.0-only

use std::future::{self, Future};
use std::io;
use std::io::Write;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::pin::{Pin, pin};
use std::task::{Context, Poll};

use ftlproxy_wire::session::ExportId;
use ftlproxy_wire::{ControlRequest, RequestId};
use tokio::io::AsyncWrite;
use tokio::runtime::{Builder, Runtime};

use super::{Connection, Writer, read_frame};

fn release(id: u64) -> Vec<u8> {
    let mut frame = Vec::new();
    ControlRequest::ReleaseExport(ExportId(7))
        .encode(RequestId(id), &mut frame)
        .unwrap();
    frame
}

async fn queue_release(writer: &Writer, id: u64) {
    writer
        .frames
        .queue(|out| ControlRequest::ReleaseExport(ExportId(7)).encode(RequestId(id), out))
        .await
        .unwrap();
}

fn runtime() -> Runtime {
    Builder::new_current_thread().enable_io().build().unwrap()
}

fn nonblocking_pair() -> (UnixStream, UnixStream) {
    let (registered, peer) = UnixStream::pair().unwrap();
    registered.set_nonblocking(true).unwrap();
    peer.set_nonblocking(true).unwrap();
    (registered, peer)
}

#[test]
fn the_halves_of_a_registered_socket_carry_frames_both_ways_and_end_with_a_half_close() {
    runtime().block_on(async {
        let (registered, peer) = nonblocking_pair();
        let Connection {
            reading: mut registered_reading,
            writing: registered_writing,
        } = Connection::vsock(OwnedFd::from(registered)).unwrap();
        let Connection {
            reading: mut peer_reading,
            writing: peer_writing,
        } = Connection::unix(tokio::net::UnixStream::from_std(peer).unwrap());
        let registered_writer = Writer::spawn(registered_writing);
        let peer_writer = Writer::spawn(peer_writing);

        queue_release(&registered_writer, 1).await;
        queue_release(&registered_writer, 2).await;
        assert_eq!(
            read_frame(&mut peer_reading).await.unwrap(),
            Some(release(1))
        );
        assert_eq!(
            read_frame(&mut peer_reading).await.unwrap(),
            Some(release(2))
        );
        queue_release(&peer_writer, 3).await;
        assert_eq!(
            read_frame(&mut registered_reading).await.unwrap(),
            Some(release(3))
        );

        registered_writer.finish.finish();
        registered_writer.written.await.unwrap().unwrap();
        assert_eq!(read_frame(&mut peer_reading).await.unwrap(), None);
        queue_release(&peer_writer, 4).await;
        assert_eq!(
            read_frame(&mut registered_reading).await.unwrap(),
            Some(release(4))
        );
        peer_writer.finish.finish();
        peer_writer.written.await.unwrap().unwrap();
        assert_eq!(read_frame(&mut registered_reading).await.unwrap(), None);
    });
}

#[test]
fn a_stream_that_ends_inside_a_frame_fails_as_cut_short() {
    runtime().block_on(async {
        let (registered, mut peer) = nonblocking_pair();
        let Connection { mut reading, .. } = Connection::vsock(OwnedFd::from(registered)).unwrap();
        let frame = release(1);
        peer.write_all(&frame[..frame.len() - 1]).unwrap();
        drop(peer);
        let error = read_frame(&mut reading).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    });
}

struct TakesNoBytes;

impl AsyncWrite for TakesNoBytes {
    fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, _: &[u8]) -> Poll<io::Result<usize>> {
        Poll::Pending
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Pending
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Pending
    }
}

#[test]
fn a_frame_waits_for_room_while_the_stream_takes_no_bytes() {
    runtime().block_on(async {
        let writer = Writer::spawn(Box::new(TakesNoBytes));
        queue_release(&writer, 1).await;
        queue_release(&writer, 2).await;
        let mut third = pin!(queue_release(&writer, 3));
        let polled = future::poll_fn(|cx| Poll::Ready(third.as_mut().poll(cx))).await;
        assert!(
            polled.is_pending(),
            "the stream holds the first frame and the writer the second"
        );
    });
}
