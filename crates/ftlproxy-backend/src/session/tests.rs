// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_backend_objects::{Failure, MapRefusal};
use ftlproxy_executor::{Denied, Session};
use ftlproxy_log::{Event as LogEvent, Log, RegionMapFailure, RegionMapOutcome, RegionStep};
use ftlproxy_wire::session::ObjectId;
use ftlproxy_wire::{Errno, SessionId};

use super::SessionThread;
use crate::bench::Bench;
use crate::delivery::Rings;
use ftlproxy_backend_test_support::NoIoctls;

impl Bench {
    fn logged_for(&self, session: u32, failure: Failure) -> Vec<LogEvent> {
        let rings = Rings::new(&self.vrings, &self.device.shared);
        let display = self.device.current_display();
        let mut thread: SessionThread<'_, NoIoctls, dyn Session> = SessionThread {
            id: SessionId(1),
            generation: self.generation(),
            executor: SessionId(session),
            open: None,
            lost: false,
            display: &display,
            rings: &rings,
        };
        thread.fail(failure);
        let records = Log::read(self.log.path()).unwrap();
        records.into_iter().map(|record| record.event).collect()
    }
}

#[test]
fn a_call_that_the_objects_refused_is_logged_as_refused() {
    let failure = Failure::Refused {
        nr: 0x45,
        selector: Some(2),
        errno: Errno::EINVAL,
    };
    let logged = Bench::new().logged_for(7, failure);
    let call = LogEvent::CallRefused {
        session: 7,
        nr: 0x45,
        selector: Some(2),
        errno: Errno::EINVAL.get(),
    };
    assert_eq!(logged, [call]);
}

#[test]
fn a_map_that_the_objects_refused_is_logged_as_a_failed_map_of_the_region() {
    let failure = Failure::MapRefused {
        object: ObjectId::new(3).unwrap(),
        refusal: MapRefusal::UnknownObject,
    };
    let logged = Bench::new().logged_for(7, failure);
    let failed = LogEvent::Region {
        session: 7,
        object: 3,
        step: RegionStep::Map(RegionMapOutcome::Failed {
            errno: Errno::EINVAL.get(),
            cause: RegionMapFailure::UnknownObject,
        }),
    };
    assert_eq!(logged, [failed]);
}

#[test]
fn a_call_that_the_executor_denied_is_not_logged_again() {
    let failure = Failure::Call(Denied::Reserved.into());
    assert_eq!(Bench::new().logged_for(7, failure), []);
}
