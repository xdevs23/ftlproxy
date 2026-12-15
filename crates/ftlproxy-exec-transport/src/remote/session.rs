// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;

use ftlproxy_executor::{CallError, Events, Session};
use ftlproxy_wire::session::{FromHost, SessionEvent, SessionOpen, SessionReply, SessionRequest};
use ftlproxy_wire::{ClientToken, Errno, Reply, RequestId, SessionId};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;
use tokio::task::{self, JoinHandle};

use super::requests::{Requests, Unanswered, Waiting, resume_panic};
use crate::address::Address;
use crate::runtime::SharedRuntime;
use crate::stream::{Connection, Reading, read_frame};

type Answer = Result<SessionReply<Vec<u8>>, Errno>;

const OPEN: RequestId = RequestId(1);

pub(super) struct RemoteSession {
    id: SessionId,
    runtime: Arc<SharedRuntime>,
    requests: Requests<Answer>,
    dispatch: Option<JoinHandle<()>>,
}

impl RemoteSession {
    pub(super) fn open(
        runtime: Arc<SharedRuntime>,
        address: &Address,
        client: ClientToken,
        events: Events,
    ) -> Result<RemoteSession, Errno> {
        let (id, requests, dispatch) = runtime.block_on(async {
            let mut connection = address.connect().await.map_err(|_| Errno::ECANCELED)?;
            let id = open_on(&mut connection, client).await?;
            let (sent, received) = mpsc::unbounded_channel();
            let requests = Requests::start(connection, move |reading, waiting| {
                read_session(reading, waiting, sent)
            });
            let dispatch = task::spawn_blocking(move || dispatch_events(received, &events));
            Ok((id, requests, dispatch))
        })?;
        Ok(RemoteSession {
            id,
            runtime,
            requests,
            dispatch: Some(dispatch),
        })
    }
}

async fn open_on(connection: &mut Connection, client: ClientToken) -> Result<SessionId, Errno> {
    let mut frame = Vec::new();
    SessionOpen { client }
        .encode(OPEN, &mut frame)
        .map_err(|_| Errno::ENOMEM)?;
    let sent = async {
        connection.writing.write_all(&frame).await?;
        connection.writing.flush().await?;
        read_frame(&mut connection.reading).await
    };
    let mut reply = sent
        .await
        .map_err(|_| Errno::ECANCELED)?
        .ok_or(Errno::ECANCELED)?;
    match Reply::decode_for(&mut reply, OPEN) {
        Ok(Reply::SessionOpened { session }) => Ok(session),
        Ok(Reply::Failed(errno)) => Err(errno),
        _ => Err(Errno::EIO),
    }
}

async fn read_session(
    mut reading: Reading,
    waiting: Arc<Waiting<Answer>>,
    events: mpsc::UnboundedSender<SessionEvent>,
) {
    while let Ok(Some(mut frame)) = read_frame(&mut reading).await {
        let routed = match FromHost::decode(&mut frame) {
            Ok(FromHost::Reply(id, reply)) => waiting
                .answer(id, reply.map(SessionReply::into_owned))
                .is_ok(),
            Ok(FromHost::Event(event)) => events.send(event).is_ok(),
            Err(_) => false,
        };
        if !routed {
            break;
        }
    }
    waiting.end();
}

fn dispatch_events(mut received: mpsc::UnboundedReceiver<SessionEvent>, events: &Events) {
    while let Some(event) = received.blocking_recv() {
        events(event);
    }
}

impl Session for RemoteSession {
    fn id(&self) -> SessionId {
        self.id
    }

    fn run(&mut self, request: SessionRequest<&[u8]>) -> Result<SessionReply<Vec<u8>>, CallError> {
        match self.requests.request(|id, out| request.encode(id, out)) {
            Ok(reply) => reply.map_err(CallError::Refused),
            Err(Unanswered) => Err(CallError::Lost),
        }
    }

    fn drain_binds(&mut self) -> Result<(), CallError> {
        Ok(())
    }
}

impl Drop for RemoteSession {
    fn drop(&mut self) {
        self.requests.end(&self.runtime);
        let Some(dispatch) = self.dispatch.take() else {
            return;
        };
        if task::try_id() == Some(dispatch.id()) {
            return;
        }
        if let Err(panicked) = self.runtime.block_on(dispatch) {
            resume_panic(panicked);
        }
    }
}
