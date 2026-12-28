// SPDX-License-Identifier: GPL-3.0-only

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};

use ftlproxy_core::drm::GEM_CLOSE;
use ftlproxy_exec_snapshot::{Origin, Snapshot, SnapshotDrm, SnapshotIdentity};
use ftlproxy_log::{Event, Record};
use ftlproxy_vhost_test_frontend::{self as vhost_frontend, SplitQueue};
use ftlproxy_wire::{
    Call, PROTOCOL_VERSION, PciConfigHeader, Queue, Reply, Request, RequestId, SessionFile,
    SessionId,
};
use vhost::vhost_user::{Frontend, VhostUserFrontend};
use vm_memory::{Bytes, GuestAddress, GuestMemoryMmap};
use vmm_sys_util::eventfd::EventFd;

const REQUEST: GuestAddress = GuestAddress(0x8000);
const REPLY: GuestAddress = GuestAddress(0x9000);
const REPLY_LEN: u32 = 4096;
const TOO_SHORT_REPLY_LEN: u32 = 4;

struct Guest {
    frontend: Frontend,
    memory: GuestMemoryMmap,
    requests: SplitQueue,
    replies: u16,
    relay: Watcher,
}

impl Guest {
    fn connect(socket: &Path, relay: Child) -> Guest {
        let mut frontend =
            vhost_frontend::connect(socket, u64::try_from(Queue::ALL.len()).unwrap());
        let memory = vhost_frontend::guest_memory();
        vhost_frontend::set_memory(&mut frontend, &memory);
        let [requests, _events] = [Queue::Requests, Queue::Events].map(|queue| {
            let queue = SplitQueue::new(usize::from(queue.index()));
            queue.lay_out(&memory);
            queue.set_up(&mut frontend, &memory, 0);
            queue
        });
        for queue in Queue::ALL {
            frontend
                .set_vring_enable(usize::from(queue.index()), true)
                .unwrap();
        }
        Guest {
            frontend,
            memory,
            relay: Watcher::start(relay, requests.call.try_clone().unwrap()),
            requests,
            replies: 0,
        }
    }

    fn request(&mut self, id: u64, request: &Request<&[u8]>, reply_len: u32) -> Vec<u8> {
        let mut frame = Vec::new();
        request.encode(RequestId(id), &mut frame).unwrap();
        self.memory.write_slice(&frame, REQUEST).unwrap();
        let chain = [
            (REQUEST, u32::try_from(frame.len()).unwrap(), false),
            (REPLY, reply_len, true),
        ];
        vhost_frontend::write_descriptors(&self.memory, self.requests.descriptors(), 0, &chain);
        self.requests.offer(&self.memory, 0);

        while self.requests.used_count(&self.memory) == self.replies {
            if let Ok(output) = self.relay.exited.try_recv() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                panic!("the relay exited before it replied: {stderr}");
            }
            let _notified = self.requests.call.read().unwrap();
        }
        let (_the_only_chain, len) = self.requests.used_entry(&self.memory, self.replies);
        self.replies = self.replies.wrapping_add(1);
        let mut reply = vec![0; usize::try_from(len).unwrap()];
        self.memory.read_slice(&mut reply, REPLY).unwrap();
        reply
    }

    fn disconnect(self) -> Output {
        drop(self.frontend);
        self.relay.output()
    }
}

struct Watcher {
    exited: Receiver<Output>,
    thread: JoinHandle<()>,
}

impl Watcher {
    fn start(relay: Child, call: EventFd) -> Watcher {
        let (sender, exited) = mpsc::channel();
        let thread = thread::spawn(move || {
            sender.send(relay.wait_with_output().unwrap()).unwrap();
            call.write(1).unwrap();
        });
        Watcher { exited, thread }
    }

    fn output(self) -> Output {
        let output = self.exited.recv().unwrap();
        self.thread.join().unwrap();
        output
    }
}

fn write_snapshot(path: &Path) {
    let snapshot = Snapshot {
        format: Snapshot::FORMAT,
        origin: Origin::Synthetic {
            description: "a device that fails every call".into(),
        },
        identity: SnapshotIdentity {
            pci_config: PciConfigHeader([0; _]),
            drm: SnapshotDrm {
                major: 1,
                minor: 0,
                patch: 0,
                name: "xe".into(),
                date: "0".into(),
                desc: String::new(),
            },
            character_minors: Vec::new(),
        },
        calls: Vec::new(),
        character_calls: BTreeMap::new(),
    };
    snapshot.write(path).unwrap();
}

fn close_object_call(session: SessionId) -> Request<&'static [u8]> {
    Request::Call(Call {
        session,
        nr: GEM_CLOSE,
        args: &[0; 8],
        segments: &[],
        pages: &[],
    })
}

struct Run {
    status: ExitStatus,
    answered_calls: usize,
    stderr: Vec<String>,
    stdout: Vec<u8>,
    files_in_working_directory: usize,
}

impl Run {
    fn events(&self) -> Vec<Event> {
        self.stderr
            .iter()
            .map(|line| {
                serde_json::from_str::<Record>(line)
                    .unwrap_or_else(|error| panic!("{line}: {error}"))
                    .event
            })
            .collect()
    }
}

fn run_relay(calls: u64, call_reply_len: u32, stderr: Stdio) -> Run {
    let dir = tempfile::tempdir().unwrap();
    let snapshot = dir.path().join("snapshot.json");
    write_snapshot(&snapshot);
    let socket = dir.path().join("relay.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let working_directory = tempfile::tempdir().unwrap();
    let relay = Command::new(env!("CARGO_BIN_EXE_ftlproxy-relay"))
        .arg("--executor")
        .arg(format!("snapshot:{}", snapshot.display()))
        .current_dir(working_directory.path())
        .stdin(OwnedFd::from(listener))
        .stdout(Stdio::piped())
        .stderr(stderr)
        .spawn()
        .unwrap();

    let mut guest = Guest::connect(&socket, relay);
    let hello = Request::Hello {
        version: PROTOCOL_VERSION,
    };
    let mut identity = guest.request(1, &hello, REPLY_LEN);
    assert!(matches!(
        Reply::decode(&mut identity).unwrap(),
        (RequestId(1), Reply::Identity(_))
    ));
    let mut opened = guest.request(
        2,
        &Request::OpenSession {
            file: SessionFile::Render,
        },
        REPLY_LEN,
    );
    let (RequestId(2), Reply::SessionOpened { session }) = Reply::decode(&mut opened).unwrap()
    else {
        panic!("a session opens");
    };
    let answered_calls = (3..3 + calls)
        .map(|id| {
            let mut reply = guest.request(id, &close_object_call(session), call_reply_len);
            Reply::decode(&mut reply).is_ok_and(|(answered, _)| answered == RequestId(id))
        })
        .filter(|&answered| answered)
        .count();
    let output = guest.disconnect();

    let stderr = String::from_utf8(output.stderr).unwrap();
    Run {
        status: output.status,
        answered_calls,
        stderr: stderr.lines().map(str::to_owned).collect(),
        stdout: output.stdout,
        files_in_working_directory: fs::read_dir(working_directory.path()).unwrap().count(),
    }
}

fn assert_only_lifecycle(call_reply_len: u32) -> [usize; 2] {
    let few = run_relay(10, call_reply_len, Stdio::piped());
    let many = run_relay(1000, call_reply_len, Stdio::piped());

    for run in [&few, &many] {
        assert!(run.status.success(), "{:?}", run.stderr);
        let events = run.events();
        assert!(
            matches!(
                events[..],
                [
                    Event::Relay { .. },
                    Event::SharedRegionAbsent { .. },
                    Event::FrontendConnected,
                    Event::FrontendGone
                ]
            ),
            "{events:?}"
        );
        assert_eq!(run.stdout, b"");
        assert_eq!(run.files_in_working_directory, 0);
    }
    assert_eq!(
        few.stderr.len(),
        many.stderr.len(),
        "{:?}\n{:?}",
        few.stderr,
        many.stderr
    );
    [few.answered_calls, many.answered_calls]
}

#[test]
fn without_a_log_directory_the_relay_writes_only_its_lifecycle_to_standard_error() {
    assert_eq!(assert_only_lifecycle(REPLY_LEN), [10, 1000]);
}

#[test]
fn without_a_log_directory_requests_that_fail_add_no_line_to_standard_error() {
    assert_eq!(assert_only_lifecycle(TOO_SHORT_REPLY_LEN), [0, 0]);
}

#[test]
fn a_relay_whose_standard_error_is_closed_serves_the_guest_and_exits_with_a_failure() {
    let (reader, writer) = io::pipe().unwrap();
    drop(reader);

    let run = run_relay(10, REPLY_LEN, Stdio::from(writer));

    assert_eq!(run.status.code(), Some(1));
}
