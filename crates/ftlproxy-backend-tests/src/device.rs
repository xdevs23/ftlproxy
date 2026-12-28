// SPDX-License-Identifier: GPL-3.0-only

use std::num::NonZeroU64;
use std::os::unix::net::UnixListener;
use std::sync::Arc;
use std::thread;

use ftlproxy_core::host::HostVendor;
use ftlproxy_executor::Executor;
use ftlproxy_log::{Log, LogFile};
use ftlproxy_wire::session::Executed;

use ftlproxy_backend::{HelloReplies, Immediate};
use ftlproxy_backend_test_support::NoIoctls;
use ftlproxy_residency_mirrored::Mirrored;
use ftlproxy_wire::{Call, Called, Errno, Reply, Request, RequestId, SessionId};

use self::driver::Driver;

mod backend_channel;
mod concurrent_calls;
mod deferred_bind;
mod display;
mod driver;
mod fake;
mod file_mapping;
mod hello_delay;
mod in_process;
mod lifecycle;
mod region;
mod requests;
mod shares;

struct Served {
    dir: tempfile::TempDir,
    log: std::path::PathBuf,
    serving: thread::JoinHandle<std::io::Result<()>>,
}

fn serve(executor: impl Executor + 'static) -> (Driver, Served) {
    serve_with(executor, NoIoctls, None, Arc::new(Immediate))
}

fn serve_with<R: HostVendor>(
    executor: impl Executor + 'static,
    registry: R,
    region: Option<NonZeroU64>,
    hello: Arc<dyn HelloReplies>,
) -> (Driver, Served) {
    let executor: Arc<dyn Executor> = Arc::new(executor);
    serve_device(move |listener, log| {
        ftlproxy_backend::serve(
            executor,
            registry,
            Arc::new(Mirrored),
            region,
            listener,
            log,
            hello,
        )
    })
}

fn serve_device(
    serve: impl FnOnce(UnixListener, &Arc<Log>) -> std::io::Result<()> + Send + 'static,
) -> (Driver, Served) {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("ftlproxy.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let file = LogFile::create(dir.path(), "test-backend").unwrap();
    let log = file.log().clone();
    let serving = thread::spawn(move || serve(listener, &log));
    let served = Served {
        dir,
        log: file.path().to_owned(),
        serving,
    };
    (Driver::connect(&socket), served)
}

fn connect(executor: impl Executor + 'static) -> (Driver, tempfile::TempDir, std::path::PathBuf) {
    let (driver, served) = serve(executor);
    (driver, served.dir, served.log)
}

fn reply(frame: &mut [u8], id: u64) -> Reply<&mut [u8]> {
    let (answered, reply) = Reply::decode(frame).unwrap();
    assert_eq!(answered, RequestId(id));
    reply
}

fn call(session: SessionId, nr: u32) -> Request<&'static [u8]> {
    Request::Call(Call {
        session,
        nr,
        args: &[7; 8],
        segments: &[],
        pages: &[],
    })
}

fn echoed(frame: &mut [u8], id: u64) -> bool {
    let executed = reply(frame, id);
    matches!(executed, Reply::Called(Executed { called: Called { result: Ok(_), args }, .. }) if args == [7; 8])
}

fn failed(frame: &mut [u8], id: u64) -> Option<Errno> {
    match reply(frame, id) {
        Reply::Failed(errno) => Some(errno),
        _ => None,
    }
}

fn identity_of(frame: &mut [u8], id: u64) -> bool {
    matches!(reply(frame, id), Reply::Identity(_))
}
