// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::panic;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::{OutOfMemory, RequestId};
use tokio::sync::oneshot;
use tokio::task::{self, JoinError, JoinHandle};

use crate::runtime::SharedRuntime;
use crate::stream::{Connection, FinishWriting, Frames, Reading, Writer, WriterEnded};

pub(crate) struct Requests<R> {
    frames: Frames,
    next: AtomicU64,
    waiting: Arc<Waiting<R>>,
    ending: Option<Ending>,
}

struct Ending {
    finish: FinishWriting,
    written: JoinHandle<io::Result<()>>,
    read: JoinHandle<()>,
}

#[derive(Debug)]
pub(crate) struct Unanswered;

#[derive(Debug)]
pub(crate) struct Unrequested;

pub(crate) struct Waiting<R>(Mutex<Waiters<R>>);

enum Waiters<R> {
    Open(HashMap<RequestId, oneshot::Sender<R>>),
    Ended,
}

impl<R: Send + 'static> Requests<R> {
    /// Starts the writer and the reader of `connection` on the runtime that this runs in.
    pub(crate) fn start<F>(
        connection: Connection,
        read: impl FnOnce(Reading, Arc<Waiting<R>>) -> F,
    ) -> Requests<R>
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let Connection { reading, writing } = connection;
        let Writer {
            frames,
            finish,
            written,
        } = Writer::spawn(writing);
        let waiting = Arc::new(Waiting(Mutex::new(Waiters::Open(HashMap::new()))));
        let read = task::spawn(read(reading, waiting.clone()));
        Requests {
            frames,
            next: AtomicU64::new(1),
            waiting,
            ending: Some(Ending {
                finish,
                written,
                read,
            }),
        }
    }

    /// Sends a request and blocks until its reply arrives, so it must not run on a worker of the
    /// runtime.
    pub(crate) fn request(
        &self,
        encode: impl FnOnce(RequestId, &mut Vec<u8>) -> Result<(), OutOfMemory>,
    ) -> Result<R, Unanswered> {
        let id = RequestId(self.next.fetch_add(1, Ordering::Relaxed));
        let reply = self.waiting.wait(id)?;
        if let Err(WriterEnded) = self.frames.queue_blocking(|out| encode(id, out)) {
            self.waiting.forget(id);
            return Err(Unanswered);
        }
        reply.blocking_recv().map_err(|_| Unanswered)
    }

    pub(crate) fn end(&mut self, runtime: &SharedRuntime) {
        let Some(Ending {
            finish,
            written,
            read,
        }) = self.ending.take()
        else {
            return;
        };
        finish.finish();
        let (written, read) = runtime.block_on(async { (written.await, read.await) });
        match written {
            Ok(Ok(())) => {}
            Ok(Err(unsent_because_the_stream_broke)) => drop(unsent_because_the_stream_broke),
            Err(panicked) => resume_panic(panicked),
        }
        if let Err(panicked) = read {
            resume_panic(panicked);
        }
    }
}

pub(crate) fn resume_panic(ended: JoinError) {
    if let Ok(panic) = ended.try_into_panic()
        && !thread::panicking()
    {
        panic::resume_unwind(panic);
    }
}

impl<R> Waiting<R> {
    fn wait(&self, id: RequestId) -> Result<oneshot::Receiver<R>, Unanswered> {
        match &mut *lock(&self.0) {
            Waiters::Open(waiters) => {
                let (reply, replied) = oneshot::channel();
                match waiters.insert(id, reply) {
                    None => Ok(replied),
                    Some(earlier_with_the_same_id) => {
                        drop(earlier_with_the_same_id);
                        Err(Unanswered)
                    }
                }
            }
            Waiters::Ended => Err(Unanswered),
        }
    }

    fn forget(&self, id: RequestId) {
        if let Waiters::Open(waiters) = &mut *lock(&self.0) {
            drop(waiters.remove(&id));
        }
    }

    pub(crate) fn answer(&self, id: RequestId, reply: R) -> Result<(), Unrequested> {
        let waiter = match &mut *lock(&self.0) {
            Waiters::Open(waiters) => waiters.remove(&id).ok_or(Unrequested)?,
            Waiters::Ended => return Err(Unrequested),
        };
        waiter.send(reply).or_else(|unawaited| {
            drop(unawaited);
            Ok(())
        })
    }

    pub(crate) fn end(&self) {
        drop(std::mem::replace(&mut *lock(&self.0), Waiters::Ended));
    }
}
