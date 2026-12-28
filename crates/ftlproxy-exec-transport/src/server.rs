// SPDX-License-Identifier: GPL-3.0-only

use std::io;
use std::sync::Arc;

use ftlproxy_executor::Executor;
use ftlproxy_log::{Event, Log};
use ftlproxy_wire::session::SessionOpen;
use ftlproxy_wire::{ControlRequest, Errno, Reply, RequestId, WireError};
use tokio::runtime::Runtime;
use tokio::sync::mpsc;
use tokio::task::{self, JoinError};

use crate::clients::Clients;
use crate::listener::{Accepting, Listener};
use crate::named_tasks::NamedTasks;
use crate::runtime::runtime_with_unbounded_blocking_pool;
use crate::serve_error::ServeError;
use crate::shutdown::{Shutdown, ShutdownRequests, shutdown_requests};
use crate::stream::{Connection, Frames, Reading, Writer, WriterEnded, read_frame};

mod accept;
mod control;
mod open_connections;
mod session;
mod sessions;

use accept::{AcceptStopped, Arrival, accept};
use open_connections::OpenConnections;
use sessions::Sessions;

pub struct Server(Arc<Shared>);

pub struct Listening<'a> {
    shared: Arc<Shared>,
    runtime: Runtime,
    listeners: &'a [Listener],
    accepting: Vec<Accepting>,
}

struct Shared {
    executor: Arc<dyn Executor>,
    version: u32,
    log: Arc<Log>,
    sessions: Sessions,
    clients: Clients,
}

type Connections = NamedTasks<String, io::Result<()>>;

impl Server {
    pub fn new(executor: Arc<dyn Executor>, version: u32, log: Arc<Log>) -> Server {
        Server(Arc::new(Shared {
            executor,
            version,
            log,
            sessions: Sessions::default(),
            clients: Clients::default(),
        }))
    }

    /// # Errors
    ///
    /// Fails with [`ServeError::Runtime`] or [`ServeError::Register`].
    pub fn listen<'a>(&self, listeners: &'a [Listener]) -> Result<Listening<'a>, ServeError> {
        let runtime = runtime_with_unbounded_blocking_pool().map_err(ServeError::Runtime)?;
        let accepting = runtime.block_on(async {
            listeners
                .iter()
                .map(|listener| {
                    listener.accepting().map_err(|error| ServeError::Register {
                        listener: listener.address(),
                        error,
                    })
                })
                .collect::<Result<Vec<_>, _>>()
        })?;
        Ok(Listening {
            shared: self.0.clone(),
            runtime,
            listeners,
            accepting,
        })
    }
}

impl Listening<'_> {
    /// Drains on the first request of `shutdown`: stops accepting, ends each stream once its
    /// request in flight is answered and returns once every session closed and every client ended.
    /// Aborts the streams still open on the second request.
    ///
    /// # Errors
    ///
    /// Fails with [`ServeError::Broken`] or [`ServeError::DescriptorsExhausted`] once a listener
    /// stops accepting, after draining.
    pub fn serve(self, shutdown: Shutdown) -> Result<(), ServeError> {
        let Listening {
            shared,
            runtime,
            listeners,
            accepting,
        } = self;
        let served = runtime.block_on(serve_listeners(
            &shared,
            listeners,
            accepting,
            &shutdown.requests(),
        ));
        runtime.shutdown_background();
        drop(shutdown);
        served
    }
}

async fn serve_listeners(
    shared: &Arc<Shared>,
    listeners: &[Listener],
    accepting: Vec<Accepting>,
    shutdown: &ShutdownRequests,
) -> Result<(), ServeError> {
    let (arrived, mut arrivals) = mpsc::unbounded_channel();
    let open_connections = OpenConnections::new();
    let mut accept_loops = NamedTasks::new();
    for (listener, accepting) in listeners.iter().zip(accepting) {
        let accepted = accept(
            shared.clone(),
            accepting,
            arrived.clone(),
            open_connections.clone(),
        );
        accept_loops.spawn(listener.address(), accepted);
    }
    drop((arrived, open_connections));
    let (stop, stopping) = shutdown_requests();
    let mut connections = Connections::new();
    let served = loop {
        tokio::select! {
            () = shutdown.draining() => break Ok(()),
            Some((listener, ended)) = accept_loops.join_next() => match ended {
                Ok(Ok(())) => {}
                Ok(Err(AcceptStopped::Broken(error))) => break Err(ServeError::Broken { listener, error }),
                Ok(Err(AcceptStopped::DescriptorsExhausted(error))) => {
                    break Err(ServeError::DescriptorsExhausted { listener, error });
                }
                Err(panicked) => {
                    let error = io::Error::other(panicked);
                    break Err(ServeError::Broken { listener, error });
                }
            },
            Some(Arrival { connection, peer, open }) = arrivals.recv() => {
                let served = serve_connection(shared.clone(), connection, peer.clone(), stopping.clone());
                connections.spawn(peer, async move {
                    let served = served.await;
                    drop(open);
                    served
                });
            }
            Some((peer, ended)) = connections.join_next() => {
                report(&shared.log, peer, ended);
            }
        }
    };
    stop.request();
    accept_loops.abort_all();
    while let Some((_, ended)) = accept_loops.join_next().await {
        report_accept_loop(&shared.log, ended);
    }
    drop(arrivals);
    tokio::select! {
        () = report_ended(&shared.log, &mut connections) => {}
        () = shutdown.aborting() => {}
    }
    connections.abort_all();
    report_ended(&shared.log, &mut connections).await;
    served
}

async fn report_ended(log: &Log, connections: &mut Connections) {
    while let Some((peer, ended)) = connections.join_next().await {
        report(log, peer, ended);
    }
}

fn report(log: &Log, peer: String, ended: Result<io::Result<()>, JoinError>) {
    let error = match ended {
        Ok(Ok(())) => return,
        Ok(Err(error)) => error.to_string(),
        Err(failed) => failed.to_string(),
    };
    log.write(Event::ConnectionFailed { peer, error });
}

fn report_accept_loop(log: &Log, ended: Result<Result<(), AcceptStopped>, JoinError>) {
    let error = match ended {
        Ok(Ok(())) => return,
        Ok(Err(AcceptStopped::Broken(error) | AcceptStopped::DescriptorsExhausted(error))) => {
            error.to_string()
        }
        Err(aborted) if aborted.is_cancelled() => return,
        Err(panicked) => panicked.to_string(),
    };
    log.write(Event::AcceptFailed { error });
}

async fn serve_connection(
    shared: Arc<Shared>,
    connection: Connection,
    peer: String,
    stopping: ShutdownRequests,
) -> io::Result<()> {
    let Connection { reading, writing } = connection;
    let Writer {
        frames,
        finish,
        written,
    } = Writer::spawn(writing);
    let served = serve_stream(&shared, reading, &frames, &peer, &stopping).await;
    drop(frames);
    finish.finish();
    let written = written
        .await
        .map_err(io::Error::other)
        .and_then(|written| written);
    served.and(written)
}

async fn serve_stream(
    shared: &Arc<Shared>,
    mut reading: Reading,
    frames: &Frames,
    peer: &str,
    stopping: &ShutdownRequests,
) -> io::Result<()> {
    let Some(mut first) = next_frame(&mut reading, stopping).await? else {
        return Ok(());
    };
    if ControlRequest::decode(&mut first).is_ok() {
        let peer = peer.to_owned();
        shared.log.write(Event::ControlStream { peer });
        return control::serve(shared, reading, frames, first, stopping).await;
    }
    let (id, SessionOpen { client, file }) = SessionOpen::decode(&mut first).map_err(invalid)?;
    match shared.clients.get(client) {
        Some(client) => {
            let opening = session::Opening { id, client, file };
            session::serve(shared, reading, frames, opening, peer, stopping).await
        }
        None => answer::<&[u8]>(frames, id, Err(Errno::EACCES)).await,
    }
}

async fn next_frame(
    reading: &mut Reading,
    stopping: &ShutdownRequests,
) -> io::Result<Option<Vec<u8>>> {
    tokio::select! {
        frame = read_frame(reading) => frame,
        () = stopping.draining() => Ok(None),
    }
}

async fn answer<B: AsRef<[u8]>>(
    frames: &Frames,
    id: RequestId,
    reply: Result<Reply<B>, Errno>,
) -> io::Result<()> {
    frames
        .queue(|out| match reply {
            Ok(reply) => reply.encode(id, out),
            Err(errno) => Reply::<&[u8]>::Failed(errno).encode(id, out),
        })
        .await
        .map_err(writer_ended)
}

fn writer_ended(_: WriterEnded) -> io::Error {
    io::ErrorKind::BrokenPipe.into()
}

fn invalid(_: WireError) -> io::Error {
    io::ErrorKind::InvalidData.into()
}

async fn blocking<T: Send + 'static>(run: impl FnOnce() -> T + Send + 'static) -> io::Result<T> {
    task::spawn_blocking(run).await.map_err(io::Error::other)
}
