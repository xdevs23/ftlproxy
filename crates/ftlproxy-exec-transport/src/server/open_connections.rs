// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;

use tokio::sync::watch;

#[derive(Clone)]
pub(super) struct OpenConnections(Arc<watch::Sender<usize>>);

pub(super) struct OpenConnection(Arc<watch::Sender<usize>>);

impl OpenConnections {
    pub(super) fn new() -> OpenConnections {
        OpenConnections(Arc::new(watch::Sender::new(0)))
    }

    pub(super) fn open(&self) -> OpenConnection {
        self.0.send_modify(|open| *open += 1);
        OpenConnection(self.0.clone())
    }

    pub(super) fn watch(&self) -> watch::Receiver<usize> {
        self.0.subscribe()
    }
}

impl Drop for OpenConnection {
    fn drop(&mut self) {
        self.0.send_modify(|open| *open -= 1);
    }
}
