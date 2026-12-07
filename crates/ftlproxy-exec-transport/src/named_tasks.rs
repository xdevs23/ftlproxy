// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::future::Future;

use tokio::task::{Id, JoinError, JoinSet};

pub(crate) struct NamedTasks<N, T> {
    tasks: JoinSet<T>,
    names: HashMap<Id, N>,
}

impl<N, T: Send + 'static> NamedTasks<N, T> {
    pub(crate) fn new() -> NamedTasks<N, T> {
        NamedTasks {
            tasks: JoinSet::new(),
            names: HashMap::new(),
        }
    }

    pub(crate) fn spawn(&mut self, name: N, task: impl Future<Output = T> + Send + 'static) {
        let id = self.tasks.spawn(task).id();
        let earlier = self.names.insert(id, name);
        debug_assert!(earlier.is_none(), "the ids of running tasks are unique");
    }

    pub(crate) async fn join_next(&mut self) -> Option<(N, Result<T, JoinError>)> {
        let ended = self.tasks.join_next_with_id().await?;
        let id = match &ended {
            Ok((id, _)) => *id,
            Err(failed) => failed.id(),
        };
        let name = self.names.remove(&id)?;
        Some((name, ended.map(|(_, output)| output)))
    }

    pub(crate) fn abort_all(&mut self) {
        self.tasks.abort_all();
    }
}
