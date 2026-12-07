// SPDX-License-Identifier: GPL-3.0-only

use std::future::Future;
use std::io;
use std::thread;

use tokio::runtime::{Builder, Handle, Runtime};

pub(crate) fn runtime_with_unbounded_blocking_pool() -> io::Result<Runtime> {
    let workers = thread::available_parallelism()?.get();
    Builder::new_multi_thread()
        .worker_threads(workers)
        .max_blocking_threads(usize::MAX - workers)
        .enable_all()
        .build()
}

pub(crate) struct SharedRuntime {
    handle: Handle,
    runtime: Option<Runtime>,
}

impl SharedRuntime {
    pub(crate) fn new(runtime: Runtime) -> SharedRuntime {
        SharedRuntime {
            handle: runtime.handle().clone(),
            runtime: Some(runtime),
        }
    }

    pub(crate) fn block_on<F: Future>(&self, future: F) -> F::Output {
        self.handle.block_on(future)
    }
}

impl Drop for SharedRuntime {
    fn drop(&mut self) {
        let Some(runtime) = self.runtime.take() else {
            return;
        };
        if Handle::try_current().is_ok() {
            runtime.shutdown_background();
        } else {
            drop(runtime);
        }
    }
}
