// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

use ftlproxy_core::walk::{Completion, Dir, DriverQueueState, Name, Queue, SubmittedWork};
use ftlproxy_uapi_nouveau::{
    DRM_NOUVEAU_EXEC_PUSH_NO_PREFETCH, DrmNouveauExec, DrmNouveauExecPush,
};
use ftlproxy_wire::Errno;

use super::{Recorder, Seen, refusal, walked, walked_by};
use crate::Refusal;
use crate::exec::{Exec, Push};

fn exec() -> DrmNouveauExec {
    DrmNouveauExec {
        channel: 2,
        push_count: 3,
        wait_count: 1,
        sig_count: 2,
        ..Default::default()
    }
}

fn submitted(completion: Option<Completion>) -> Seen {
    Seen::SplitSyncs {
        waits: 1,
        signals: 2,
        work: SubmittedWork::Exec {
            queue: 2,
            completion,
            writes_user_fences: Some(false),
        },
    }
}

#[test]
fn a_submission_names_its_channel_and_hands_its_push_buffers_and_syncs_to_the_visitor() {
    let channel = Seen::Names(
        2,
        Name::Queue {
            unknown: Errno::ENOENT,
        },
    );
    assert_eq!(
        walked::<Exec>(exec()),
        [
            channel,
            Seen::Array(3, Dir::In),
            Seen::Scalar,
            submitted(None)
        ]
    );
}

#[test]
fn a_submission_on_a_tracked_channel_completes_as_the_vm_of_the_channel_does() {
    let recorder = Recorder {
        queue: Some(Queue {
            state: DriverQueueState::new(0),
            completion: Completion::Syncobj,
        }),
        ..Recorder::default()
    };
    let seen = walked_by::<Exec>(recorder, exec());
    assert_eq!(seen.last(), Some(&submitted(Some(Completion::Syncobj))));
}

#[test]
fn a_push_buffer_is_an_address_and_a_length_with_only_the_flag_that_nouveau_knows() {
    let push = DrmNouveauExecPush {
        va: 0x10_0000,
        va_len: 0x40,
        flags: DRM_NOUVEAU_EXEC_PUSH_NO_PREFETCH,
    };
    assert_eq!(walked::<Push>(push), [const { Seen::Scalar }; 3]);
    let unknown = DrmNouveauExecPush { flags: 2, ..push };
    assert_eq!(
        refusal::<Push>(unknown),
        (Refusal::UnknownFlag, Errno::EINVAL)
    );
}
