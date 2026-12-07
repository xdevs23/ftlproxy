// SPDX-License-Identifier: GPL-3.0-only

use std::future::Future;
use std::io;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::thread;

use ftlproxy_wire::{
    ControlReply, ControlRequest, EXECUTOR_PROTOCOL_VERSION, Errno, RequestId, Status,
};
use tokio::task::{JoinError, JoinSet};

use super::{Shared, blocking, invalid, next_frame, writer_ended};
use crate::clients::Registered;
use crate::shutdown::ShutdownRequests;
use crate::stream::{Frames, Reading};

pub(super) async fn serve(
    shared: &Arc<Shared>,
    mut reading: Reading,
    frames: &Frames,
    first: Vec<u8>,
    stopping: &ShutdownRequests,
) -> io::Result<()> {
    let mut stream = ControlStream {
        shared: shared.clone(),
        frames: frames.clone(),
        registered: None,
        requests: JoinSet::new(),
        most_requests_in_flight: thread::available_parallelism()?,
    };
    let served = stream.serve(&mut reading, first, stopping).await;
    let ended = stream.end().await;
    served.and(ended)
}

struct ControlStream {
    shared: Arc<Shared>,
    frames: Frames,
    registered: Option<Registered>,
    requests: JoinSet<io::Result<()>>,
    most_requests_in_flight: NonZeroUsize,
}

impl ControlStream {
    async fn serve(
        &mut self,
        reading: &mut Reading,
        mut frame: Vec<u8>,
        stopping: &ShutdownRequests,
    ) -> io::Result<()> {
        loop {
            self.answer(frame).await?;
            let next = next_frame(reading, stopping);
            tokio::pin!(next);
            frame = loop {
                tokio::select! {
                    next = &mut next => match next? {
                        Some(frame) => break frame,
                        None => return Ok(()),
                    },
                    Some(answered) = self.requests.join_next() => answered_request(answered)?,
                }
            };
        }
    }

    async fn answer(&mut self, mut frame: Vec<u8>) -> io::Result<()> {
        let (id, request) = ControlRequest::decode(&mut frame).map_err(invalid)?;
        match request {
            ControlRequest::Hello { version } if version != EXECUTOR_PROTOCOL_VERSION => {
                let refused = ControlReply::<&[u8]>::Failed(Errno::EPROTO);
                reply(&self.frames, id, &refused).await
            }
            ControlRequest::Hello { .. } => {
                let hello = self.hello().await?;
                reply(&self.frames, id, &hello).await
            }
            ControlRequest::Status => {
                let (shared, frames) = (self.shared.clone(), self.frames.clone());
                self.run_request(async move {
                    let executor = shared.executor.clone();
                    let health = blocking(move || executor.health()).await?;
                    let status = Status {
                        version: shared.version,
                        sessions: shared.sessions.count(),
                        health,
                    };
                    reply(&frames, id, &ControlReply::<&[u8]>::Status(status)).await
                })
                .await
            }
            ControlRequest::ReleaseExport(export) => {
                let Some(client) = self.registered.as_ref().map(|it| it.client().clone()) else {
                    let unknown = ControlReply::<&[u8]>::Failed(Errno::ENOENT);
                    return reply(&self.frames, id, &unknown).await;
                };
                let frames = self.frames.clone();
                self.run_request(async move {
                    let released = blocking(move || client.release(export)).await?;
                    let answer: ControlReply<&[u8]> =
                        released.map_or_else(ControlReply::Failed, |()| ControlReply::Released);
                    reply(&frames, id, &answer).await
                })
                .await
            }
        }
    }

    async fn run_request(
        &mut self,
        request: impl Future<Output = io::Result<()>> + Send + 'static,
    ) -> io::Result<()> {
        while self.requests.len() >= self.most_requests_in_flight.get() {
            if let Some(answered) = self.requests.join_next().await {
                answered_request(answered)?;
            }
        }
        drop(self.requests.spawn(request));
        Ok(())
    }

    async fn hello(&mut self) -> io::Result<ControlReply<Vec<u8>>> {
        let executor = self.shared.executor.clone();
        let device = match blocking(move || executor.identity()).await? {
            Ok(device) => device,
            Err(errno) => return Ok(ControlReply::Failed(errno)),
        };
        let client = match &self.registered {
            Some(registered) => registered.token(),
            None => match self.shared.clients.register(self.shared.executor.clone()) {
                Ok(new) => self.registered.insert(new).token(),
                Err(errno) => return Ok(ControlReply::Failed(errno)),
            },
        };
        Ok(ControlReply::Device { client, device })
    }

    async fn end(mut self) -> io::Result<()> {
        let mut ended = Ok(());
        while let Some(answered) = self.requests.join_next().await {
            ended = ended.and(answered_request(answered));
        }
        if let Some(registered) = self.registered.take() {
            blocking(move || drop(registered)).await?;
        }
        ended
    }
}

fn answered_request(answered: Result<io::Result<()>, JoinError>) -> io::Result<()> {
    answered.map_err(io::Error::other)?
}

async fn reply<B: AsRef<[u8]>>(
    frames: &Frames,
    id: RequestId,
    reply: &ControlReply<B>,
) -> io::Result<()> {
    frames
        .queue(|out| reply.encode(id, out))
        .await
        .map_err(writer_ended)
}
