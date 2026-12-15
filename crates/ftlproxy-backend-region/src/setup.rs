// SPDX-License-Identifier: GPL-3.0-only

use std::fs::File;
use std::num::NonZeroU64;
use std::sync::Arc;

use ftlproxy_log::{
    Event, Log, LogFile, RangeAfterRefusal, RegionMapOutcome, RegionStep, RegionUnmapOutcome,
};
use ftlproxy_residency::Source;
use ftlproxy_wire::session::ObjectId;
use ftlproxy_wire::{Errno, SessionId, SessionObject};
use tempfile::TempDir;

use crate::Region;
use crate::fake::{self, Fake, Running};

pub(crate) const EXECUTOR: SessionId = SessionId(7);

pub(crate) const PAGE: NonZeroU64 = NonZeroU64::new(4096).unwrap();

pub(crate) struct Setup {
    pub(crate) region: Arc<Region>,
    pub(crate) fake: Arc<Fake>,
    log: LogFile,
    _dir: TempDir,
}

impl Setup {
    pub(crate) fn new(size: u64) -> Setup {
        Setup::with_page(size, PAGE)
    }

    pub(crate) fn with_page(size: u64, page: NonZeroU64) -> Setup {
        Setup::with_huge_page(size, page, None)
    }

    pub(crate) fn with_huge_page(
        size: u64,
        page: NonZeroU64,
        huge_page: Option<NonZeroU64>,
    ) -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let log = LogFile::create(dir.path(), "test-region").unwrap();
        let (region, fake) = fake::region_with_huge_page(size, page, huge_page, log.log());
        Setup {
            region,
            fake,
            log,
            _dir: dir,
        }
    }

    pub(crate) fn map(&self, object: SessionObject, file: &File, len: u64) -> Result<u64, Errno> {
        self.map_in(0, object, file, len)
    }

    pub(crate) fn map_in(
        &self,
        generation: u64,
        object: SessionObject,
        file: &File,
        len: u64,
    ) -> Result<u64, Errno> {
        let guest = |object| {
            self.fake.release(object);
            self.region.acked(object);
        };
        self.region.map(
            generation,
            EXECUTOR,
            object,
            &source(file, len),
            &Running(guest),
        )
    }

    pub(crate) fn events(&self) -> Vec<Event> {
        let records = Log::read(self.log.path()).unwrap();
        records.into_iter().map(|record| record.event).collect()
    }

    pub(crate) fn failures(&self) -> usize {
        let failed = |event: &Event| {
            matches!(
                event,
                Event::Region {
                    step: RegionStep::Map(RegionMapOutcome::Failed { .. })
                        | RegionStep::Unmap {
                            outcome: RegionUnmapOutcome::Refused {
                                range: RangeAfterRefusal::StillAllocated,
                                ..
                            },
                            ..
                        },
                    ..
                }
            )
        };
        self.events().iter().filter(|event| failed(event)).count()
    }
}

pub(crate) fn source(file: &File, len: u64) -> Source {
    Source {
        file: Arc::new(file.try_clone().unwrap()),
        offset: 0,
        len,
    }
}

pub(crate) fn object(session: u32, id: u32) -> SessionObject {
    SessionObject {
        session: SessionId(session),
        object: ObjectId::new(id).unwrap(),
    }
}

pub(crate) fn files<const N: usize>() -> [File; N] {
    [(); N].map(|()| tempfile::tempfile().unwrap())
}

pub(crate) fn never(object: SessionObject) {
    panic!("{object:?} was released");
}
