// SPDX-License-Identifier: GPL-3.0-only

use std::os::unix::net::UnixStream;
use std::path::Path;
use std::{error, fmt, io};

use wayland_client::globals::{BindError, GlobalError, GlobalListContents};
use wayland_client::protocol::wl_registry;
use wayland_client::{ConnectError, Connection, Dispatch, DispatchError, QueueHandle};

pub(crate) fn connect(socket: &Path) -> Result<Connection, ConnectionError> {
    let stream = UnixStream::connect(socket).map_err(ConnectionError::Socket)?;
    Connection::from_socket(stream).map_err(ConnectionError::Connect)
}

pub(crate) struct Registry;

impl<State> Dispatch<wl_registry::WlRegistry, GlobalListContents, State> for Registry
where
    State: Dispatch<wl_registry::WlRegistry, GlobalListContents>,
{
    fn event(
        _: &mut State,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<State>,
    ) {
    }
}

#[derive(Debug)]
pub(crate) enum ConnectionError {
    Socket(io::Error),
    Connect(ConnectError),
    Globals(GlobalError),
    Bind(BindError),
    Dispatch(DispatchError),
}

impl fmt::Display for ConnectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConnectionError::Socket(error) => write!(f, "connect to the compositor: {error}"),
            ConnectionError::Connect(error) => write!(f, "set up the Wayland connection: {error}"),
            ConnectionError::Globals(error) => write!(f, "list the globals: {error}"),
            ConnectionError::Bind(error) => write!(f, "bind a global: {error}"),
            ConnectionError::Dispatch(error) => {
                write!(f, "exchange messages with the compositor: {error}")
            }
        }
    }
}

impl error::Error for ConnectionError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            ConnectionError::Socket(error) => Some(error),
            ConnectionError::Connect(error) => Some(error),
            ConnectionError::Globals(error) => Some(error),
            ConnectionError::Bind(error) => Some(error),
            ConnectionError::Dispatch(error) => Some(error),
        }
    }
}
