// SPDX-License-Identifier: GPL-3.0-only

use std::net::Shutdown;
use std::os::unix::net::UnixDatagram;
use std::panic;
use std::path::Path;
use std::sync::Arc;
use std::thread;

use ftlproxy_backend_hello_delay::HelloDelay;

use crate::test_relay_error::TestRelayError;

pub(crate) struct HelloReleases {
    socket: UnixDatagram,
    delay: Arc<HelloDelay>,
}

impl HelloReleases {
    pub(crate) fn bind(path: &Path) -> Result<HelloReleases, TestRelayError> {
        let socket = UnixDatagram::bind(path).map_err(|error| TestRelayError::BindHelloSocket {
            path: path.to_owned(),
            error,
        })?;
        Ok(HelloReleases {
            socket,
            delay: Arc::default(),
        })
    }

    pub(crate) fn delay(&self) -> Arc<HelloDelay> {
        self.delay.clone()
    }

    pub(crate) fn pass_during<T>(&self, relay: impl FnOnce() -> T) -> Result<T, TestRelayError> {
        let socket = self
            .socket
            .try_clone()
            .map_err(TestRelayError::StartReleases)?;
        let delay = self.delay.clone();
        let passing = thread::Builder::new()
            .name("hello releases".into())
            .spawn(move || pass_releases(&socket, &delay))
            .map_err(TestRelayError::StartReleases)?;
        let relayed = relay();
        self.socket
            .shutdown(Shutdown::Read)
            .map_err(TestRelayError::StopReleases)?;
        passing
            .join()
            .unwrap_or_else(|panic| panic::resume_unwind(panic))?;
        Ok(relayed)
    }
}

fn pass_releases(socket: &UnixDatagram, delay: &HelloDelay) -> Result<(), TestRelayError> {
    while socket
        .recv(&mut [0])
        .map_err(TestRelayError::ReadReleases)?
        > 0
    {
        delay.release();
    }
    Ok(())
}

#[cfg(test)]
mod tests;
