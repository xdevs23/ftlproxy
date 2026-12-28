// SPDX-License-Identifier: GPL-3.0-only

use std::io;
use std::sync::Arc;

use ftlproxy_executor::{CallError, Events, Session};
use ftlproxy_log::Event;
use ftlproxy_wire::session::{FromHost, SessionReply, SessionRequest};
use ftlproxy_wire::{Errno, Reply, RequestId, SessionFile};

use super::{Shared, answer, blocking, invalid, next_frame, writer_ended};
use crate::clients::Client;
use crate::shutdown::ShutdownRequests;
use crate::stream::{Frames, Reading, WriterEnded};

/// A session stream whose opening frame named a known client.
pub(super) struct Opening {
    pub(super) id: RequestId,
    pub(super) client: Arc<Client>,
    pub(super) file: SessionFile,
}

pub(super) async fn serve(
    shared: &Arc<Shared>,
    mut reading: Reading,
    frames: &Frames,
    Opening { id, client, file }: Opening,
    peer: &str,
    stopping: &ShutdownRequests,
) -> io::Result<()> {
    let open = shared.sessions.open();
    let events = events_to(frames.clone());
    let executor = shared.executor.clone();
    let group = client.group();
    let session = match blocking(move || executor.open(group, events, file)).await? {
        Ok(session) => session,
        Err(errno) => return answer::<&[u8]>(frames, id, Err(errno)).await,
    };
    let session_id = session.id();
    shared.log.write(Event::SessionStream {
        peer: peer.to_owned(),
        session: session_id.0,
    });
    let opened = Reply::SessionOpened {
        session: session_id,
    };
    let (session, served) = match answer::<&[u8]>(frames, id, Ok(opened)).await {
        Ok(()) => serve_requests(session, &client, &mut reading, frames, stopping).await,
        Err(error) => (Some(session), Err(error)),
    };
    let closed = match session {
        Some(session) => blocking(move || drop(session)).await,
        None => Ok(()),
    };
    drop(open);
    served.and(closed)
}

fn events_to(frames: Frames) -> Events {
    Arc::new(move |event| {
        let event = FromHost::<&[u8]>::Event(event);
        match frames.queue_blocking(|out| event.encode(out)) {
            Ok(()) | Err(WriterEnded) => {}
        }
    })
}

async fn serve_requests(
    mut session: Box<dyn Session>,
    client: &Arc<Client>,
    reading: &mut Reading,
    frames: &Frames,
    stopping: &ShutdownRequests,
) -> (Option<Box<dyn Session>>, io::Result<()>) {
    loop {
        let frame = match next_frame(reading, stopping).await {
            Ok(Some(frame)) => frame,
            Ok(None) => return (Some(session), Ok(())),
            Err(error) => return (Some(session), Err(error)),
        };
        let client = client.clone();
        let ran = blocking(move || {
            let handled = run_request(&mut *session, &client, frame);
            (session, handled)
        })
        .await;
        let handled = match ran {
            Ok((returned, handled)) => {
                session = returned;
                handled
            }
            Err(panicked) => return (None, Err(panicked)),
        };
        let queued = match handled {
            Ok(Handled::Answered(id, reply)) => frames
                .queue(|out| FromHost::Reply(id, reply).encode(out))
                .await
                .map_err(writer_ended),
            Ok(Handled::Lost) => return (Some(session), Ok(())),
            Err(error) => Err(error),
        };
        if let Err(error) = queued {
            return (Some(session), Err(error));
        }
    }
}

enum Handled {
    Answered(RequestId, Result<SessionReply<Vec<u8>>, Errno>),
    Lost,
}

fn run_request(
    session: &mut dyn Session,
    client: &Client,
    mut frame: Vec<u8>,
) -> io::Result<Handled> {
    let (id, request) = SessionRequest::decode(&mut frame).map_err(invalid)?;
    let reply = match request {
        SessionRequest::Import(export) if !client.holds(export) => Err(Errno::ENOENT),
        request => match session.run(request.shared()) {
            Ok(SessionReply::Exported(export)) => {
                client.hold(export).map(|()| SessionReply::Exported(export))
            }
            Ok(reply) => Ok(reply),
            Err(CallError::Lost) => return Ok(Handled::Lost),
            Err(refused) => Err(refused.errno()),
        },
    };
    Ok(Handled::Answered(id, reply))
}
