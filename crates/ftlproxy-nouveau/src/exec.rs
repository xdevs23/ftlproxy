// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! Submissions: `EXEC`, after `drivers/gpu/drm/nouveau/nouveau_exec.c`.

use ftlproxy_core::walk::{Dir, Name, SubmittedWork, SyncArray, Visitor, Walk};
use ftlproxy_uapi_nouveau::{
    DRM_NOUVEAU_EXEC_PUSH_NO_PREFETCH, DrmNouveauExec, DrmNouveauExecPush,
};
use ftlproxy_wire::Errno;

use crate::Refusal;
use crate::sync::{SyncSignal, SyncWait};

pub(crate) struct Exec;

impl Walk for Exec {
    type Struct = DrmNouveauExec;

    fn walk<V: Visitor>(s: &mut DrmNouveauExec, v: &mut V) -> Result<(), V::Error> {
        let queue = v.queue(s.channel, Errno::ENOENT)?;
        let work = SubmittedWork::Exec {
            queue: s.channel,
            completion: queue.map(|queue| queue.completion),
            writes_user_fences: Some(false),
        };
        v.names(
            &mut s.channel,
            Name::Queue {
                unknown: Errno::ENOENT,
            },
        )?;
        v.array::<Push>(&mut s.push_ptr, s.push_count, Dir::In)?;
        v.scalar(&mut s.push_count)?;
        let waits = SyncArray {
            ptr: &mut s.wait_ptr,
            count: &mut s.wait_count,
        };
        let signals = SyncArray {
            ptr: &mut s.sig_ptr,
            count: &mut s.sig_count,
        };
        v.split_syncs::<SyncWait, SyncSignal>(waits, signals, work)
    }
}

/// A push buffer of a submission: an address of the VM of the file and a length, which the GPU
/// reads.
pub(crate) struct Push;

impl Walk for Push {
    type Struct = DrmNouveauExecPush;

    fn walk<V: Visitor>(s: &mut DrmNouveauExecPush, v: &mut V) -> Result<(), V::Error> {
        if s.flags & !DRM_NOUVEAU_EXEC_PUSH_NO_PREFETCH != 0 {
            return v.deny(&Refusal::UnknownFlag);
        }
        v.scalar(&mut s.va)?;
        v.scalar(&mut s.va_len)?;
        v.scalar(&mut s.flags)
    }
}
