// SPDX-License-Identifier: GPL-3.0-only

use std::io;
use std::sync::Arc;

use ftlproxy_executor::{DisplayFiles, Events, Executor, Session, SessionGroup};
use ftlproxy_wire::session::{ExportId, SessionOpen};
use ftlproxy_wire::{
    ClientToken, ControlReply, ControlRequest, DeviceIdentity, EXECUTOR_PROTOCOL_VERSION, Errno,
    Health, SessionFile, Status, frame_request,
};

use crate::ConnectError;
use crate::address::Address;
use crate::runtime::{SharedRuntime, runtime_with_unbounded_blocking_pool};
use crate::stream::{Reading, read_frame};

mod requests;
mod session;

use requests::{Requests, Waiting};
use session::RemoteSession;

/// An executor on a host service, reached over its own runtime. Connecting, dropping it, and
/// running requests on or dropping its sessions block on that runtime, so none of them may run on
/// a worker thread of a Tokio runtime.
pub struct Remote {
    runtime: Arc<SharedRuntime>,
    address: Address,
    control: Requests<Vec<u8>>,
    client: ClientToken,
    device: DeviceIdentity<Vec<u8>>,
}

impl Remote {
    /// # Errors
    ///
    /// Fails with [`ConnectError`].
    pub fn connect(address: Address) -> Result<Remote, ConnectError> {
        let runtime = runtime_with_unbounded_blocking_pool().map_err(ConnectError::Runtime)?;
        let runtime = SharedRuntime::new(runtime);
        let mut control = runtime
            .block_on(async {
                let connection = address.connect().await?;
                io::Result::Ok(Requests::start(connection, read_control))
            })
            .map_err(ConnectError::Connect)?;
        let hello = say_hello(&control).map_err(|errno| match errno {
            Errno::EPROTO => ConnectError::OtherProtocolVersion,
            errno => ConnectError::Hello(errno),
        });
        let (client, device) = match hello {
            Ok(hello) => hello,
            Err(error) => {
                control.end(&runtime);
                return Err(error);
            }
        };
        Ok(Remote {
            runtime: Arc::new(runtime),
            address,
            control,
            client,
            device,
        })
    }

    /// # Errors
    ///
    /// Fails with the error number of the status request.
    pub fn status(&self) -> Result<Status, Errno> {
        control(
            &self.control,
            &ControlRequest::Status,
            |reply| match reply {
                ControlReply::Status(status) => Some(status),
                _ => None,
            },
        )
    }
}

async fn read_control(mut reading: Reading, waiting: Arc<Waiting<Vec<u8>>>) {
    while let Ok(Some(frame)) = read_frame(&mut reading).await {
        let Ok(id) = frame_request(&frame) else {
            break;
        };
        if waiting.answer(id, frame).is_err() {
            break;
        }
    }
    waiting.end();
}

fn control<T>(
    requests: &Requests<Vec<u8>>,
    request: &ControlRequest,
    read: impl FnOnce(ControlReply<&mut [u8]>) -> Option<T>,
) -> Result<T, Errno> {
    let mut frame = requests
        .request(|id, frame| request.encode(id, frame))
        .map_err(|_| Errno::ECANCELED)?;
    match ControlReply::decode(&mut frame) {
        Ok((_, ControlReply::Failed(errno))) => Err(errno),
        Ok((_, reply)) => read(reply).ok_or(Errno::EIO),
        Err(_) => Err(Errno::EIO),
    }
}

fn say_hello(
    requests: &Requests<Vec<u8>>,
) -> Result<(ClientToken, DeviceIdentity<Vec<u8>>), Errno> {
    let hello = ControlRequest::Hello {
        version: EXECUTOR_PROTOCOL_VERSION,
    };
    control(requests, &hello, |reply| match reply {
        ControlReply::Device { client, device } => Some((client, device.into_owned())),
        _ => None,
    })
}

impl Executor for Remote {
    fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
        Ok(self.device.clone())
    }

    /// Opens a session of the client of the executor on the host service, which groups the
    /// sessions of each client, so the sessions that one remote executor opens form one group.
    fn open(
        &self,
        _: SessionGroup,
        events: Events,
        file: SessionFile,
    ) -> Result<Box<dyn Session>, Errno> {
        let open = SessionOpen {
            client: self.client,
            file,
        };
        let session = RemoteSession::open(self.runtime.clone(), &self.address, open, events)?;
        Ok(Box::new(session))
    }

    fn health(&self) -> Health {
        self.status().map_or(Health::Lost, |status| status.health)
    }

    fn replies(&self) -> bool {
        true
    }

    fn runs_work(&self) -> bool {
        true
    }

    fn release_export(&self, export: ExportId) -> Result<(), Errno> {
        let release = ControlRequest::ReleaseExport(export);
        control(&self.control, &release, |reply| match reply {
            ControlReply::Released => Some(()),
            _ => None,
        })
    }

    fn display_files(&self) -> Option<&dyn DisplayFiles> {
        None
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        self.control.end(&self.runtime);
    }
}
