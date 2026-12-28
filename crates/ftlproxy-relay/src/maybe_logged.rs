// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_exec_wrappers::Logged;
use ftlproxy_executor::{
    DisplayFiles, Events, Executor, InProcessExecutor, InProcessSession, Session, SessionGroup,
};
use ftlproxy_vendors_host::Vendor;
use ftlproxy_wire::session::ExportId;
use ftlproxy_wire::{DeviceIdentity, Errno, Health, SessionFile};

pub(crate) enum MaybeLogged<E> {
    Bare(E),
    Logged(Logged<E, Vendor>),
}

impl<E: Executor> MaybeLogged<E> {
    fn executor(&self) -> &dyn Executor {
        match self {
            MaybeLogged::Bare(executor) => executor,
            MaybeLogged::Logged(executor) => executor,
        }
    }
}

impl<E: Executor> Executor for MaybeLogged<E> {
    fn identity(&self) -> Result<DeviceIdentity<Vec<u8>>, Errno> {
        self.executor().identity()
    }

    fn open(
        &self,
        group: SessionGroup,
        events: Events,
        file: SessionFile,
    ) -> Result<Box<dyn Session>, Errno> {
        self.executor().open(group, events, file)
    }

    fn health(&self) -> Health {
        self.executor().health()
    }

    fn replies(&self) -> bool {
        self.executor().replies()
    }

    fn runs_work(&self) -> bool {
        self.executor().runs_work()
    }

    fn release_export(&self, export: ExportId) -> Result<(), Errno> {
        self.executor().release_export(export)
    }

    fn display_files(&self) -> Option<&dyn DisplayFiles> {
        self.executor().display_files()
    }
}

impl<E: InProcessExecutor> InProcessExecutor for MaybeLogged<E> {
    fn open_in_process(
        &self,
        group: SessionGroup,
        events: Events,
        file: SessionFile,
    ) -> Result<Box<dyn InProcessSession>, Errno> {
        match self {
            MaybeLogged::Bare(executor) => executor.open_in_process(group, events, file),
            MaybeLogged::Logged(executor) => executor.open_in_process(group, events, file),
        }
    }
}
