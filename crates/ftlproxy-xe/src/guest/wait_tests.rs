// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

extern crate std;

use std::vec;
use std::vec::Vec;

use ftlproxy_core::driver::Condition;
use ftlproxy_uapi_xe::DRM_XE_UFENCE_WAIT_OP_EQ;
use ftlproxy_wire::session::Compare;

use super::*;

#[derive(Debug, PartialEq, Eq)]
enum Asked {
    CheckQueue(QueueId),
    QueueBanned(QueueId),
    Clock(ClockId),
    Ticks {
        timeout: i64,
        absolute: bool,
    },
    Wait {
        addr: u64,
        condition: Condition,
        queue: Option<QueueId>,
        ticks: u64,
    },
}

struct Recording {
    queues: Vec<QueueId>,
    banned: Vec<QueueId>,
    waited: Result<(), Errno>,
    now: u64,
    asked: Vec<Asked>,
}

const STEP: u64 = 100;

const TICKS: u64 = 42;

impl Recording {
    fn new(queues: &[QueueId]) -> Recording {
        Recording {
            queues: queues.to_vec(),
            banned: Vec::new(),
            waited: Ok(()),
            now: 0,
            asked: Vec::new(),
        }
    }
}

impl GuestServices for Recording {
    fn mmap_offset(&mut self, _: u32) -> Result<u64, Errno> {
        unreachable!("a wait maps no object")
    }

    fn check_queue(&mut self, queue: QueueId) -> Result<(), Errno> {
        self.asked.push(Asked::CheckQueue(queue));
        self.queues
            .contains(&queue)
            .then_some(())
            .ok_or(Errno::ENOENT)
    }

    fn queue_banned(&mut self, queue: QueueId) -> Result<bool, Errno> {
        self.asked.push(Asked::QueueBanned(queue));
        if !self.queues.contains(&queue) {
            return Err(Errno::ENOENT);
        }
        Ok(self.banned.contains(&queue))
    }

    fn clock(&mut self, clock: ClockId) -> Result<u64, Errno> {
        self.asked.push(Asked::Clock(clock));
        self.now += STEP;
        Ok(self.now)
    }

    fn ticks(&mut self, timeout: i64, absolute: bool) -> u64 {
        self.asked.push(Asked::Ticks { timeout, absolute });
        TICKS
    }

    fn wait(
        &mut self,
        addr: u64,
        condition: Condition,
        queue: Option<QueueId>,
        ticks: u64,
    ) -> Result<(), Errno> {
        self.asked.push(Asked::Wait {
            addr,
            condition,
            queue,
            ticks,
        });
        self.waited
    }
}

const ADDR: u64 = 0x1000;

fn queue(raw: u32) -> QueueId {
    QueueId::new(raw).unwrap()
}

fn wait(exec_queue_id: u32, timeout: i64, flags: u32) -> DrmXeWaitUserFence {
    DrmXeWaitUserFence {
        addr: ADDR,
        op: narrow(DRM_XE_UFENCE_WAIT_OP_EQ),
        flags: narrow(flags),
        value: 7,
        mask: 0xff,
        timeout,
        exec_queue_id,
        ..Default::default()
    }
}

const CONDITION: Condition = Condition {
    value: 7,
    mask: 0xff,
    compare: Compare::Equal,
};

fn monotonic() -> Asked {
    Asked::Clock(ClockId::Monotonic)
}

#[test]
fn a_queue_that_the_file_lacks_fails_before_any_clock_or_wait() {
    let mut guest = Recording::new(&[queue(2)]);
    let mut args = wait(3, -1, 0);
    assert_eq!(wait_user_fence(&mut args, &mut guest), Err(Errno::ENOENT));
    assert_eq!(guest.asked, [Asked::CheckQueue(queue(3))]);
    assert_eq!(args.timeout, -1, "a failed lookup leaves the timeout");
}

#[test]
fn a_queue_that_the_file_has_is_looked_up_first_and_goes_to_the_wait() {
    let mut guest = Recording::new(&[queue(3)]);
    let mut args = wait(3, 1000, 0);
    assert_eq!(wait_user_fence(&mut args, &mut guest), Ok(()));
    assert_eq!(
        guest.asked,
        [
            Asked::CheckQueue(queue(3)),
            Asked::Ticks {
                timeout: 1000,
                absolute: false
            },
            monotonic(),
            Asked::Wait {
                addr: ADDR,
                condition: CONDITION,
                queue: Some(queue(3)),
                ticks: TICKS
            },
            monotonic(),
        ]
    );
}

#[test]
fn a_negative_timeout_waits_for_ever_and_the_argument_becomes_the_largest() {
    for flags in [0, DRM_XE_UFENCE_WAIT_FLAG_ABSTIME] {
        let mut guest = Recording::new(&[]);
        let mut args = wait(0, -5, flags);
        assert_eq!(wait_user_fence(&mut args, &mut guest), Ok(()));
        let mut expected = vec![
            monotonic(),
            Asked::Wait {
                addr: ADDR,
                condition: CONDITION,
                queue: None,
                ticks: FOREVER,
            },
        ];
        let timeout = if flags == 0 {
            expected.push(monotonic());
            i64::MAX - i64::try_from(STEP).unwrap()
        } else {
            i64::MAX
        };
        assert_eq!(guest.asked, expected, "flags {flags}");
        assert_eq!(args.timeout, timeout, "flags {flags}");
    }
}

#[test]
fn an_absolute_timeout_converts_to_ticks_and_stays_as_it_is() {
    let mut guest = Recording::new(&[]);
    let mut args = wait(0, 5000, DRM_XE_UFENCE_WAIT_FLAG_ABSTIME);
    assert_eq!(wait_user_fence(&mut args, &mut guest), Ok(()));
    assert_eq!(
        guest.asked,
        [
            Asked::Ticks {
                timeout: 5000,
                absolute: true
            },
            monotonic(),
            Asked::Wait {
                addr: ADDR,
                condition: CONDITION,
                queue: None,
                ticks: TICKS
            },
        ],
        "an absolute wait reads the clock once, before the wait"
    );
    assert_eq!(args.timeout, 5000);
}

#[test]
fn a_wait_that_times_out_still_returns_what_was_left_of_the_timeout() {
    let mut guest = Recording::new(&[]);
    guest.waited = Err(Errno::ETIME);
    let mut args = wait(0, 1000, 0);
    assert_eq!(wait_user_fence(&mut args, &mut guest), Err(Errno::ETIME));
    assert_eq!(
        guest.asked,
        [
            Asked::Ticks {
                timeout: 1000,
                absolute: false
            },
            monotonic(),
            Asked::Wait {
                addr: ADDR,
                condition: CONDITION,
                queue: None,
                ticks: TICKS
            },
            monotonic(),
        ]
    );
    assert_eq!(args.timeout, 1000 - i64::try_from(STEP).unwrap());
}

#[test]
fn arguments_that_xe_refuses_fail_before_the_lookup_of_the_queue() {
    let unaligned = DrmXeWaitUserFence {
        addr: ADDR + 4,
        ..wait(3, 1000, 0)
    };
    let unknown_operation = DrmXeWaitUserFence {
        op: 6,
        ..wait(3, 1000, 0)
    };
    let unknown_flag = wait(3, 1000, 2);
    for mut args in [unaligned, unknown_operation, unknown_flag] {
        let mut guest = Recording::new(&[]);
        assert_eq!(wait_user_fence(&mut args, &mut guest), Err(Errno::EINVAL));
        assert_eq!(guest.asked, []);
    }
}

#[test]
fn exec_queue_get_property_ban_reads_guest_state_and_validates_fields() {
    assert!(!Xe.forwards(EXEC_QUEUE_GET_PROPERTY));
    let mut guest = Recording::new(&[queue(3), queue(4)]);
    guest.banned.push(queue(4));

    let mut healthy = DrmXeExecQueueGetProperty {
        exec_queue_id: 3,
        property: DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN,
        value: 99,
        ..Default::default()
    };
    assert_eq!(
        Xe.local(EXEC_QUEUE_GET_PROPERTY, healthy.as_mut_bytes(), &mut guest),
        Some(Ok(()))
    );
    assert_eq!(healthy.value, 0);

    let mut banned = DrmXeExecQueueGetProperty {
        exec_queue_id: 4,
        property: DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN,
        ..Default::default()
    };
    assert_eq!(
        Xe.local(EXEC_QUEUE_GET_PROPERTY, banned.as_mut_bytes(), &mut guest),
        Some(Ok(()))
    );
    assert_eq!(banned.value, 1);

    for unknown in [0, 5] {
        for property in [
            DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN,
            DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN + 1,
        ] {
            let mut args = DrmXeExecQueueGetProperty {
                exec_queue_id: unknown,
                property,
                ..Default::default()
            };
            assert_eq!(
                Xe.local(EXEC_QUEUE_GET_PROPERTY, args.as_mut_bytes(), &mut guest),
                Some(Err(Errno::ENOENT))
            );
        }
    }

    assert_eq!(
        guest.asked,
        [
            Asked::QueueBanned(queue(3)),
            Asked::QueueBanned(queue(4)),
            Asked::QueueBanned(queue(5)),
            Asked::QueueBanned(queue(5)),
        ]
    );
    guest.asked.clear();

    let mut bad_property = DrmXeExecQueueGetProperty {
        exec_queue_id: 3,
        property: DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN + 1,
        ..Default::default()
    };
    assert_eq!(
        Xe.local(
            EXEC_QUEUE_GET_PROPERTY,
            bad_property.as_mut_bytes(),
            &mut guest
        ),
        Some(Err(Errno::EINVAL))
    );
    assert_eq!(guest.asked, [Asked::QueueBanned(queue(3))]);
    guest.asked.clear();

    for mut invalid in [
        DrmXeExecQueueGetProperty {
            extensions: 1,
            exec_queue_id: 5,
            property: DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN,
            ..Default::default()
        },
        DrmXeExecQueueGetProperty {
            exec_queue_id: 5,
            property: DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN,
            reserved: [1, 0],
            ..Default::default()
        },
        DrmXeExecQueueGetProperty {
            exec_queue_id: 5,
            property: DRM_XE_EXEC_QUEUE_GET_PROPERTY_BAN,
            reserved: [0, 1],
            ..Default::default()
        },
    ] {
        assert_eq!(
            Xe.local(EXEC_QUEUE_GET_PROPERTY, invalid.as_mut_bytes(), &mut guest),
            Some(Err(Errno::EINVAL))
        );
    }
    assert_eq!(guest.asked, []);
}
