// SPDX-License-Identifier: GPL-3.0-only

use std::sync::Arc;

use ftlproxy_backend::Immediate;
use ftlproxy_executor::{
    BindCall, CallError, Events, FileMapping, InProcess, InProcessExecutor, InProcessSession,
    MemoryBind, MemoryError, MemoryWatch, ObjectFile, ObjectFileError, SessionGroup,
};
use ftlproxy_log::{Event as LogEvent, Log};
use ftlproxy_residency_direct::Direct;
use ftlproxy_uapi_xe::{
    DRM_XE_VM_CREATE_FLAG_FAULT_MODE, DRM_XE_VM_CREATE_FLAG_LR_MODE, DrmXeVmCreate,
};
use ftlproxy_wire::session::{Executed, ObjectId, SessionVm, Watch};
use ftlproxy_wire::{Call, Errno, Request, SessionFile};
use ftlproxy_xe::nr::VM_CREATE;
use zerocopy::IntoBytes;

use super::fake::{FakeExecutor, FakeSession, gated_executor};
use super::{failed, serve_device};
use crate::xe_vendor;

impl InProcessExecutor for FakeExecutor {
    fn open_in_process(
        &self,
        _: SessionGroup,
        events: Events,
        _: SessionFile,
    ) -> Result<Box<dyn InProcessSession>, Errno> {
        Ok(Box::new(self.session(events)))
    }
}

impl InProcess for FakeSession {
    fn bind_memory(&mut self, _: MemoryBind) -> Result<(), MemoryError> {
        unreachable!("no test in direct mode binds memory")
    }

    fn bind_call(&mut self, _: BindCall<'_>) -> Result<Executed<Vec<u8>>, CallError> {
        unreachable!("no test in direct mode binds")
    }

    fn watch_memory(&mut self, _: Watch, _: MemoryWatch) -> Result<(), CallError> {
        unreachable!("no test in direct mode watches memory")
    }

    fn unbind(&mut self, _: SessionVm, _: u64, _: u64) -> Result<(), MemoryError> {
        unreachable!("no test in direct mode unbinds")
    }

    fn object_file(&mut self, _: ObjectId) -> Result<ObjectFile, ObjectFileError> {
        unreachable!("no test in direct mode maps an object")
    }

    fn file_mapping(&mut self, _: u64) -> Result<FileMapping, CallError> {
        if self.refuses_file_mapping() {
            return Err(CallError::Refused(Errno::EINVAL));
        }
        Ok(FileMapping {
            file: Arc::new(tempfile::tempfile().unwrap()),
            writable: self.files_writable,
        })
    }
}

#[test]
fn a_call_that_the_objects_deny_fails_and_is_logged_as_denied() {
    let executor: Arc<dyn InProcessExecutor> = Arc::new(gated_executor().0);
    let (mut driver, served) = serve_device(move |listener, log| {
        let residency = Arc::new(Direct::new(xe_vendor()));
        let hello = Arc::new(Immediate);
        ftlproxy_backend::serve_in_process(
            executor,
            xe_vendor(),
            residency,
            None,
            listener,
            log,
            hello,
        )
    });
    let session = driver.open(1);
    let fault = DrmXeVmCreate {
        flags: DRM_XE_VM_CREATE_FLAG_LR_MODE | DRM_XE_VM_CREATE_FLAG_FAULT_MODE,
        ..Default::default()
    };
    let request = Request::Call(Call {
        session,
        nr: VM_CREATE,
        args: fault.as_bytes(),
        segments: &[],
        pages: &[],
    });
    let mut frame = driver.request(2, &request);
    assert_eq!(failed(&mut frame, 2), Some(Errno::EINVAL), "a denied use");
    let denied: Vec<_> = Log::read(&served.log)
        .unwrap()
        .into_iter()
        .map(|record| record.event)
        .filter(|event| matches!(event, LogEvent::CallDenied { .. }))
        .collect();
    assert!(
        matches!(
            denied.as_slice(),
            [LogEvent::CallDenied {
                session: 1,
                nr: VM_CREATE,
                selector: None,
                ..
            }]
        ),
        "{denied:?}"
    );
}
