// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_core::walk::{Completion, Registry};
use ftlproxy_executor::Session;
use ftlproxy_log::CompletionStep;
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{Compare, Fence, ObjectId, QueueId, Watch};

use super::call::Exec;
use super::sync::synced_objects;
use super::usage::RepeatedExec;
use super::watches::{HostWatch, Purpose};
use super::{Failure, Objects, SessionOps};

impl<R: Registry, S: SessionOps + ?Sized> Objects<R, S> {
    pub(super) fn submitted(
        &mut self,
        session: &mut S,
        exec: Exec,
        fence: Option<Fence>,
    ) -> Result<(), Failure> {
        match (exec.completion, fence) {
            (Some(Completion::Syncobj), Some(fence)) => {
                let synced = synced_objects(&mut self.residents, self.synced);
                let broken_reply = |RepeatedExec| Failure::Completion {
                    step: CompletionStep::Reply,
                    error: None,
                };
                self.usage.submitted(fence, synced).map_err(broken_reply)?;
            }
            (Some(Completion::UserFence), None) if exec.writes_user_fences == Some(false) => {}
            (Some(Completion::UserFence), None) => self.watch_completion(session, exec)?,
            _ => {
                let step = CompletionStep::Reply;
                return Err(Failure::Completion { step, error: None });
            }
        }
        Ok(())
    }

    fn watch_completion(&mut self, session: &mut S, exec: Exec) -> Result<(), Failure> {
        let synced = synced_objects(&mut self.residents, self.synced);
        let Some(number) = self.usage.submitted_without_point(exec.queue, synced) else {
            return Ok(());
        };
        let Some(fence) = exec.user_fence else {
            return Ok(());
        };
        let len = size_of_val(&fence.value);
        let place = self.usage.object_at(exec.queue, fence.addr, len);
        let Some(place) = place.filter(|place| self.residents.contains_key(&place.object)) else {
            return Ok(());
        };
        let id = self.watches.next();
        let watch = Watch {
            watch: id.into(),
            object: place.object,
            offset: place.offset,
            value: fence.value,
            mask: u64::MAX,
            compare: Compare::Equal,
            queue: Some(exec.queue),
        };
        session.watch(watch).map_err(|error| Failure::Completion {
            step: CompletionStep::Start,
            error: Some(error),
        })?;
        let purpose = Purpose::Completion {
            queue: exec.queue,
            exec: number,
            object: place.object,
        };
        self.watches.insert(id, purpose, Vec::new());
        Ok(())
    }

    pub(super) fn completed(
        &mut self,
        session: &mut S,
        queue: QueueId,
        exec: u64,
        result: Result<(), Errno>,
    ) -> Result<Vec<ObjectId>, Failure> {
        if let Err(errno) = result
            && errno != Errno::EIO
        {
            let step = CompletionStep::Watch;
            let error = Some(errno.into());
            return Err(Failure::Completion { step, error });
        }
        let earlier = self.watches.end_completions(queue, ..exec);
        cancel_ended(session.as_session(), earlier)?;
        Ok(self.usage.completed(queue, exec))
    }
}

pub(super) fn cancel_ended(
    session: &mut dyn Session,
    ended: impl IntoIterator<Item = HostWatch>,
) -> Result<(), Failure> {
    for id in ended {
        session
            .cancel_watch(id.into())
            .map_err(|error| Failure::Completion {
                step: CompletionStep::Cancel,
                error: Some(error),
            })?;
    }
    Ok(())
}
