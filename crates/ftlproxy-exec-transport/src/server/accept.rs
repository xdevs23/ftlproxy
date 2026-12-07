// SPDX-License-Identifier: GPL-3.0-only

use std::io;
use std::sync::Arc;

use ftlproxy_log::Event;
use rustix::io::Errno;
use tokio::sync::mpsc;

use super::Shared;
use super::open_connections::{OpenConnection, OpenConnections};
use crate::listener::{Accepted, Accepting};
use crate::stream::Connection;

pub(super) struct Arrival {
    pub(super) connection: Connection,
    pub(super) peer: String,
    pub(super) open: OpenConnection,
}

pub(super) enum AcceptStopped {
    Broken(io::Error),
    DescriptorsExhausted(io::Error),
}

enum AcceptFailure {
    Broken,
    DescriptorsExhausted,
    Connection,
}

pub(super) async fn accept(
    shared: Arc<Shared>,
    listener: Accepting,
    arrived: mpsc::UnboundedSender<Arrival>,
    open_connections: OpenConnections,
) -> Result<(), AcceptStopped> {
    let mut opened_or_closed = open_connections.watch();
    loop {
        let open_before = *opened_or_closed.borrow_and_update();
        let error = match listener.accept().await {
            Ok(Accepted::Allowed { connection, peer }) => {
                let open = open_connections.open();
                if arrived
                    .send(Arrival {
                        connection,
                        peer,
                        open,
                    })
                    .is_err()
                {
                    return Ok(());
                }
                continue;
            }
            Ok(Accepted::Refused { peer }) => {
                shared.log.write(Event::PeerRefused { peer });
                continue;
            }
            Ok(Accepted::Unusable(error)) => error,
            Err(error) => match failure(&error) {
                AcceptFailure::Broken => return Err(AcceptStopped::Broken(error)),
                AcceptFailure::DescriptorsExhausted => {
                    match opened_or_closed.has_changed() {
                        Ok(true) => continue,
                        Ok(false) if open_before == 0 => {
                            return Err(AcceptStopped::DescriptorsExhausted(error));
                        }
                        Ok(false) => {}
                        Err(_) => return Ok(()),
                    }
                    shared.log.write(Event::AcceptFailed {
                        error: error.to_string(),
                    });
                    if opened_or_closed.changed().await.is_err() {
                        return Ok(());
                    }
                    continue;
                }
                AcceptFailure::Connection => error,
            },
        };
        shared.log.write(Event::AcceptFailed {
            error: error.to_string(),
        });
    }
}

fn failure(error: &io::Error) -> AcceptFailure {
    match Errno::from_io_error(error) {
        Some(Errno::BADF | Errno::INVAL | Errno::NOTSOCK) => AcceptFailure::Broken,
        Some(Errno::MFILE | Errno::NFILE) => AcceptFailure::DescriptorsExhausted,
        _ => AcceptFailure::Connection,
    }
}

#[cfg(test)]
mod tests;
