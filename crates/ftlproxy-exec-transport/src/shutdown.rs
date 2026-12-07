// SPDX-License-Identifier: GPL-3.0-only

use std::io;
use std::thread::{self, JoinHandle};

use ftlproxy_thread_join::join;
use tokio::runtime::Builder;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::{oneshot, watch};

pub struct Shutdown {
    requests: ShutdownRequests,
    signals: Option<SignalThread>,
}

/// Requests a shutdown. Dropping every clone drains like a first request and never aborts.
#[derive(Clone)]
pub struct ShutdownHandle(watch::Sender<Stage>);

#[derive(Clone)]
pub(crate) struct ShutdownRequests(watch::Receiver<Stage>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Serving,
    Draining,
    Aborting,
}

impl Stage {
    fn next(self) -> Stage {
        match self {
            Stage::Serving => Stage::Draining,
            Stage::Draining | Stage::Aborting => Stage::Aborting,
        }
    }
}

struct SignalThread {
    thread: JoinHandle<()>,
    stop: oneshot::Sender<()>,
}

impl Shutdown {
    /// A shutdown that the first request of the handle drains, and the second aborts. Dropping
    /// every clone of the handle drains without aborting.
    #[must_use]
    pub fn on_request() -> (Shutdown, ShutdownHandle) {
        let (handle, requests) = shutdown_requests();
        let shutdown = Shutdown {
            requests,
            signals: None,
        };
        (shutdown, handle)
    }

    /// A shutdown that the first `SIGINT` or `SIGTERM` drains, and the second aborts. The signals
    /// no longer end the process from the return on.
    ///
    /// # Errors
    ///
    /// Fails when the handlers of the signals or their thread cannot be set up.
    pub fn on_termination_signal() -> io::Result<Shutdown> {
        let (handle, requests) = shutdown_requests();
        let runtime = Builder::new_current_thread().enable_io().build()?;
        let (mut interrupt, mut terminate) = runtime.block_on(async {
            io::Result::Ok((
                signal(SignalKind::interrupt())?,
                signal(SignalKind::terminate())?,
            ))
        })?;
        let (stop, mut stopped) = oneshot::channel();
        let thread = thread::Builder::new()
            .name("termination signals".into())
            .spawn(move || {
                runtime.block_on(async move {
                    loop {
                        tokio::select! {
                            Some(()) = interrupt.recv() => handle.request(),
                            Some(()) = terminate.recv() => handle.request(),
                            _ = &mut stopped => return,
                        }
                    }
                });
            })?;
        Ok(Shutdown {
            requests,
            signals: Some(SignalThread { thread, stop }),
        })
    }

    pub(crate) fn requests(&self) -> ShutdownRequests {
        self.requests.clone()
    }
}

pub(crate) fn shutdown_requests() -> (ShutdownHandle, ShutdownRequests) {
    let (handle, requests) = watch::channel(Stage::Serving);
    (ShutdownHandle(handle), ShutdownRequests(requests))
}

impl ShutdownHandle {
    pub fn request(&self) {
        self.0.send_modify(|stage| *stage = stage.next());
    }
}

impl ShutdownRequests {
    pub(crate) async fn draining(&self) {
        let mut stages = self.0.clone();
        match stages.wait_for(|stage| *stage != Stage::Serving).await {
            Ok(_) | Err(_) => {}
        }
    }

    pub(crate) async fn aborting(&self) {
        let mut stages = self.0.clone();
        if stages
            .wait_for(|stage| *stage == Stage::Aborting)
            .await
            .is_err()
        {
            std::future::pending::<()>().await;
        }
    }
}

impl Drop for Shutdown {
    fn drop(&mut self) {
        if let Some(SignalThread { thread, stop }) = self.signals.take() {
            match stop.send(()) {
                Ok(()) | Err(()) => {}
            }
            join(thread);
        }
    }
}
