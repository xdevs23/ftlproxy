// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::io::{IoSlice, IoSliceMut, Read, Seek, Write};
use std::mem::MaybeUninit;
use std::num::NonZeroI32;
use std::os::fd::{AsFd, OwnedFd};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;

use ftlproxy_display_uapi::DisplayToken;
use ftlproxy_wire::Errno;
use rustix::fs::{MemfdFlags, memfd_create};
use rustix::net::{
    AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, SocketAddrUnix, SocketFlags, SocketType, bind, connect,
    listen, recvmsg, sendmsg, socket_with,
};
use rustix::pipe::{PipeFlags, pipe_with};
use rustix::process::{getgid, getpid, getuid};

use crate::{ClientError, PeerCredentials, RedeemClient, Redeemer, Server, Shutdown};

struct FakeRedeemer {
    dmabufs: HashMap<DisplayToken, (Vec<u8>, u64)>,
    syncobjs: HashMap<DisplayToken, Vec<u8>>,
    peers: Mutex<Vec<PeerCredentials>>,
}

impl FakeRedeemer {
    fn new() -> FakeRedeemer {
        FakeRedeemer {
            dmabufs: HashMap::new(),
            syncobjs: HashMap::new(),
            peers: Mutex::new(Vec::new()),
        }
    }
}

fn memfd_with_bytes(name: &str, data: &[u8]) -> OwnedFd {
    let fd = memfd_create(name, MemfdFlags::CLOEXEC).unwrap();
    let mut file = std::fs::File::from(fd);
    file.write_all(data).unwrap();
    file.rewind().unwrap();
    OwnedFd::from(file)
}

fn read_all(fd: OwnedFd) -> Vec<u8> {
    let mut file = std::fs::File::from(fd);
    let mut out = Vec::new();
    let len = file.read_to_end(&mut out).unwrap();
    assert_eq!(len, out.len());
    out
}

impl Redeemer for FakeRedeemer {
    fn redeem_dmabuf(
        &self,
        token: DisplayToken,
        peer: PeerCredentials,
    ) -> Result<(OwnedFd, u64), Errno> {
        self.peers.lock().unwrap().push(peer);
        let (bytes, size) = self.dmabufs.get(&token).ok_or(Errno::ENOENT)?;
        Ok((memfd_with_bytes("dmabuf", bytes), *size))
    }

    fn redeem_syncobj(&self, token: DisplayToken, peer: PeerCredentials) -> Result<OwnedFd, Errno> {
        self.peers.lock().unwrap().push(peer);
        if token == DisplayToken([0xee; 16]) {
            return Err(Errno::EOPNOTSUPP);
        }
        let bytes = self.syncobjs.get(&token).ok_or(Errno::ENOENT)?;
        Ok(memfd_with_bytes("syncobj", bytes))
    }
}

fn start_server(
    redeemer: Arc<FakeRedeemer>,
) -> (tempfile::TempDir, PathBuf, Shutdown, thread::JoinHandle<()>) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("redeem.sock");
    let listener = socket_with(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )
    .unwrap();
    let addr = SocketAddrUnix::new(&path).unwrap();
    bind(&listener, &addr).unwrap();
    listen(&listener, 16).unwrap();

    let (server, shutdown) = Server::new(listener).unwrap();
    let handle = thread::spawn(move || {
        server.serve_with(redeemer.as_ref()).unwrap();
    });
    (dir, path, shutdown, handle)
}

#[test]
fn redeems_dmabuf_and_syncobj_with_peer_credentials() {
    let buf_token = DisplayToken([1; 16]);
    let sync_token = DisplayToken([2; 16]);
    let mut fake = FakeRedeemer::new();
    assert!(
        fake.dmabufs
            .insert(buf_token, (b"frame-pixels".to_vec(), 4096))
            .is_none()
    );
    assert!(
        fake.syncobjs
            .insert(sync_token, b"timeline-fd".to_vec())
            .is_none()
    );
    let fake = Arc::new(fake);

    let (_dir, path, shutdown, handle) = start_server(fake.clone());
    let mut client = RedeemClient::connect(&path).unwrap();

    let (dmabuf_fd, size) = client.redeem_dmabuf(buf_token).unwrap();
    assert_eq!(size, 4096);
    assert_eq!(read_all(dmabuf_fd), b"frame-pixels");

    let syncobj_fd = client.redeem_syncobj(sync_token).unwrap();
    assert_eq!(read_all(syncobj_fd), b"timeline-fd");

    let expected_peer = PeerCredentials {
        pid: NonZeroI32::new(getpid().as_raw_nonzero().get()),
        uid: getuid().as_raw(),
        gid: getgid().as_raw(),
    };
    let peers = fake.peers.lock().unwrap();
    assert_eq!(peers.as_slice(), &[expected_peer, expected_peer]);

    shutdown.stop();
    handle.join().unwrap();
}

#[test]
fn error_replies_attach_zero_fds() {
    let fake = Arc::new(FakeRedeemer::new());
    let (_dir, path, shutdown, handle) = start_server(fake);

    let mut client = RedeemClient::connect(&path).unwrap();
    let err = client.redeem_dmabuf(DisplayToken::ZERO).unwrap_err();
    assert!(matches!(err, ClientError::Remote(errno) if errno == Errno::EINVAL));

    let err = client.redeem_dmabuf(DisplayToken([9; 16])).unwrap_err();
    assert!(matches!(err, ClientError::Remote(errno) if errno == Errno::ENOENT));

    let err = client.redeem_syncobj(DisplayToken([0xee; 16])).unwrap_err();
    assert!(matches!(err, ClientError::Remote(errno) if errno == Errno::EOPNOTSUPP));

    // Also verify on a raw socket that zero SCM_RIGHTS fds are sent on error.
    let raw = socket_with(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )
    .unwrap();
    connect(&raw, &SocketAddrUnix::new(&path).unwrap()).unwrap();
    let mut req = [0u8; 20];
    req[0] = 1;
    req[1] = 1;
    req[4..20].fill(0xaa);
    let iov = [IoSlice::new(&req)];
    let mut ctrl = SendAncillaryBuffer::default();
    assert_eq!(
        sendmsg(&raw, &iov, &mut ctrl, SendFlags::NOSIGNAL).unwrap(),
        20
    );

    let mut reply = [0u8; 16];
    let mut riov = [IoSliceMut::new(&mut reply)];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut rctrl = RecvAncillaryBuffer::new(&mut space);
    let rec = recvmsg(&raw, &mut riov, &mut rctrl, RecvFlags::CMSG_CLOEXEC).unwrap();
    assert_eq!(rec.bytes, 16);
    assert_eq!(
        u32::from_le_bytes([reply[0], reply[1], reply[2], reply[3]]),
        Errno::ENOENT.get()
    );
    assert_eq!(rctrl.drain().count(), 0);

    shutdown.stop();
    handle.join().unwrap();
}

#[test]
fn rejects_malformed_frames_and_discards_client_fds() {
    let token = DisplayToken([5; 16]);
    let mut fake = FakeRedeemer::new();
    assert!(fake.dmabufs.insert(token, (b"ok".to_vec(), 2)).is_none());
    let fake = Arc::new(fake);
    let (_dir, path, shutdown, handle) = start_server(fake);

    let bad_frames: [&[u8]; 5] = [
        &[1, 1, 0],                                                    // too short
        &[1; 24],                                                      // too long (MSG_TRUNC)
        &[2, 1, 0, 0, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5], // bad version
        &[1, 9, 0, 0, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5], // bad op
        &[1, 1, 1, 0, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5, 5], // non-zero reserved
    ];

    for frame in bad_frames {
        let raw = socket_with(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )
        .unwrap();
        connect(&raw, &SocketAddrUnix::new(&path).unwrap()).unwrap();
        let iov = [IoSlice::new(frame)];
        let mut ctrl = SendAncillaryBuffer::default();
        assert_eq!(
            sendmsg(&raw, &iov, &mut ctrl, SendFlags::NOSIGNAL).unwrap(),
            frame.len()
        );
        let mut reply = [0u8; 16];
        let mut riov = [IoSliceMut::new(&mut reply)];
        let mut rctrl = RecvAncillaryBuffer::default();
        let rec = recvmsg(&raw, &mut riov, &mut rctrl, RecvFlags::empty()).unwrap();
        assert_eq!(rec.bytes, 16);
        assert_eq!(
            u32::from_le_bytes([reply[0], reply[1], reply[2], reply[3]]),
            Errno::EINVAL.get()
        );
    }

    // Send a valid request with a pipe write end attached via SCM_RIGHTS. After closing our own
    // copy of the write end and receiving the reply, reading the pipe's read end must observe EOF
    // (0 bytes), proving the server did not retain the smuggled descriptor.
    let raw = socket_with(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )
    .unwrap();
    connect(&raw, &SocketAddrUnix::new(&path).unwrap()).unwrap();
    let (pipe_read, pipe_write) = pipe_with(PipeFlags::CLOEXEC).unwrap();
    let mut req = [0u8; 20];
    req[0] = 1;
    req[1] = 1;
    req[4..20].copy_from_slice(&token.0);
    let iov = [IoSlice::new(&req)];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut ctrl = SendAncillaryBuffer::new(&mut space);
    let fds = [pipe_write.as_fd()];
    assert!(ctrl.push(SendAncillaryMessage::ScmRights(&fds)));
    assert_eq!(
        sendmsg(&raw, &iov, &mut ctrl, SendFlags::NOSIGNAL).unwrap(),
        20
    );
    drop(pipe_write);

    let mut reply = [0u8; 16];
    let mut riov = [IoSliceMut::new(&mut reply)];
    let mut rspace = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut rctrl = RecvAncillaryBuffer::new(&mut rspace);
    let rec = recvmsg(&raw, &mut riov, &mut rctrl, RecvFlags::CMSG_CLOEXEC).unwrap();
    assert_eq!(rec.bytes, 16);
    assert_eq!(
        u32::from_le_bytes([reply[0], reply[1], reply[2], reply[3]]),
        0
    );
    let got_fd = rctrl
        .drain()
        .find_map(|m| match m {
            RecvAncillaryMessage::ScmRights(mut it) => it.next(),
            _ => None,
        })
        .unwrap();
    assert_eq!(read_all(got_fd), b"ok");

    let mut probe = [0u8; 1];
    assert_eq!(rustix::io::read(&pipe_read, &mut probe), Ok(0));

    shutdown.stop();
    handle.join().unwrap();
}

#[test]
fn serves_sequential_and_concurrent_clients_and_shuts_down_cleanly() {
    let mut fake = FakeRedeemer::new();
    for i in 1u8..=8 {
        assert!(
            fake.dmabufs
                .insert(DisplayToken([i; 16]), (vec![i; 16], u64::from(i) * 1024))
                .is_none()
        );
    }
    let fake = Arc::new(fake);
    let (_dir, path, shutdown, handle) = start_server(fake);

    // Sequential requests on one connection.
    let mut seq = RedeemClient::connect(&path).unwrap();
    for i in 1u8..=4 {
        let (fd, size) = seq.redeem_dmabuf(DisplayToken([i; 16])).unwrap();
        assert_eq!(size, u64::from(i) * 1024);
        assert_eq!(read_all(fd), vec![i; 16]);
    }
    drop(seq);

    // Concurrent clients.
    let workers: Vec<_> = (1u8..=8)
        .map(|i| {
            let path = path.clone();
            thread::spawn(move || {
                let mut client = RedeemClient::connect(&path).unwrap();
                let (fd, size) = client.redeem_dmabuf(DisplayToken([i; 16])).unwrap();
                assert_eq!(size, u64::from(i) * 1024);
                assert_eq!(read_all(fd), vec![i; 16]);
            })
        })
        .collect();
    for worker in workers {
        worker.join().unwrap();
    }

    shutdown.stop();
    handle.join().unwrap();
}

#[test]
fn stalled_client_does_not_block_other_clients() {
    let token = DisplayToken([0x42; 16]);
    let mut fake = FakeRedeemer::new();
    assert!(
        fake.dmabufs
            .insert(token, (b"fresh-frame".to_vec(), 8192))
            .is_none()
    );
    let fake = Arc::new(fake);
    let (_dir, path, shutdown, handle) = start_server(fake);

    // Connect a stalled client and send requests without ever reading replies.
    let stalled = socket_with(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )
    .unwrap();
    connect(&stalled, &SocketAddrUnix::new(&path).unwrap()).unwrap();
    let mut req = [0u8; 20];
    req[0] = 1;
    req[1] = 1;
    req[4..20].copy_from_slice(&token.0);
    let iov = [IoSlice::new(&req)];
    let mut ctrl = SendAncillaryBuffer::default();
    assert_eq!(
        sendmsg(&stalled, &iov, &mut ctrl, SendFlags::NOSIGNAL).unwrap(),
        20
    );

    // Another client must still redeem cleanly while `stalled` stays open and unread.
    let mut healthy = RedeemClient::connect(&path).unwrap();
    for _ in 0..4 {
        let (fd, size) = healthy.redeem_dmabuf(token).unwrap();
        assert_eq!(size, 8192);
        assert_eq!(read_all(fd), b"fresh-frame");
    }

    drop(stalled);
    shutdown.stop();
    handle.join().unwrap();
}
