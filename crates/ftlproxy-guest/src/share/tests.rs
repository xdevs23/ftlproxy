// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

extern crate std;

use std::collections::{BTreeSet, VecDeque};
use std::vec::Vec;

use ftlproxy_wire::session::ObjectId;
use ftlproxy_wire::{Errno, OutOfMemory, Reply, Request, SessionId, SessionObject, ShareId};

use super::*;
use crate::{Backend, Wait};

const CREATOR: SessionId = SessionId(1);
const IMPORTER: SessionId = SessionId(2);
const OTHER: SessionId = SessionId(3);

fn object(session: SessionId, id: u32) -> SessionObject {
    SessionObject {
        session,
        object: ObjectId::new(id).unwrap(),
    }
}

struct List {
    homes: Vec<Home<u32>>,
    full: bool,
}

impl Deref for List {
    type Target = [Home<u32>];

    fn deref(&self) -> &[Home<u32>] {
        &self.homes
    }
}

impl HomeList for List {
    type Kept = u32;

    fn push(&mut self, home: Home<u32>) -> Result<(), (OutOfMemory, Home<u32>)> {
        if self.full {
            return Err((OutOfMemory, home));
        }
        self.homes.push(home);
        Ok(())
    }
}

struct Live(BTreeSet<SessionId>);

impl Liveness for Live {
    fn live(&self, session: SessionId) -> bool {
        self.0.contains(&session)
    }
}

fn homes(refused: Option<Errno>) -> Homes<List, u64> {
    let list = List {
        homes: Vec::new(),
        full: false,
    };
    let mut homes = Homes::new(list, refused);
    let first = Home {
        object: object(CREATOR, 10),
        kept: 1,
    };
    homes.add(first).unwrap();
    homes
}

fn live(sessions: &[SessionId]) -> Live {
    Live(sessions.iter().copied().collect())
}

fn share(id: u64, release: u64) -> Share<u64> {
    Share {
        id: ShareId(id),
        exporter: CREATOR,
        release,
    }
}

#[test]
fn a_call_names_an_object_by_its_home_in_the_session_of_the_file() {
    let mut homes = homes(None);
    assert_eq!(homes.id(Some(CREATOR)), Ok(ObjectId::new(10).unwrap()));
    assert_eq!(homes.id(Some(IMPORTER)), Err(Errno::EINVAL));
    assert_eq!(
        homes.id(None),
        Err(Errno::EINVAL),
        "a file without a session"
    );
    let imported = Home {
        object: object(IMPORTER, 20),
        kept: 2,
    };
    homes.add(imported).unwrap();
    assert_eq!(homes.id(Some(IMPORTER)), Ok(ObjectId::new(20).unwrap()));
    let sessions: Vec<SessionId> = homes.sessions().collect();
    assert_eq!(sessions, [CREATOR, IMPORTER]);
}

#[test]
fn a_home_that_does_not_fit_returns() {
    let mut homes = homes(None);
    homes.list.full = true;
    let home = Home {
        object: object(IMPORTER, 20),
        kept: 2,
    };
    let (OutOfMemory, returned) = homes.add(home).unwrap_err();
    assert_eq!(returned.kept, 2);
    assert_eq!(homes.id(Some(IMPORTER)), Err(Errno::EINVAL));
}

#[test]
fn the_own_home_comes_first_and_else_the_first_live_one() {
    let mut homes = homes(None);
    let imported = Home {
        object: object(IMPORTER, 20),
        kept: 2,
    };
    homes.add(imported).unwrap();
    let both = live(&[CREATOR, IMPORTER]);
    assert_eq!(
        homes.home_for(Some(IMPORTER), &both),
        Some(object(IMPORTER, 20))
    );
    assert_eq!(
        homes.home_for(Some(OTHER), &both),
        Some(object(CREATOR, 10))
    );
    assert_eq!(homes.home_for(None, &both), Some(object(CREATOR, 10)));
    let only_importer = live(&[IMPORTER]);
    assert_eq!(homes.live(&only_importer), Some(object(IMPORTER, 20)));
    assert_eq!(homes.home_for(Some(OTHER), &live(&[])), None);
    assert_eq!(
        homes.home_for(Some(CREATOR), &only_importer),
        Some(object(CREATOR, 10)),
        "the own home even of a lost session, whose calls fail on their own"
    );
}

#[test]
fn an_export_goes_from_a_live_home_preferring_the_one_of_the_exporter() {
    let mut homes = homes(None);
    let imported = Home {
        object: object(IMPORTER, 20),
        kept: 2,
    };
    homes.add(imported).unwrap();
    let both = live(&[CREATOR, IMPORTER]);
    assert_eq!(
        homes.export(Some(IMPORTER), &both),
        Ok(Exporting::From(object(IMPORTER, 20)))
    );
    assert_eq!(
        homes.export(None, &both),
        Ok(Exporting::From(object(CREATOR, 10)))
    );
    assert_eq!(
        homes.export(Some(CREATOR), &live(&[IMPORTER])),
        Ok(Exporting::From(object(IMPORTER, 20))),
        "the home of a lost session exports nothing"
    );
    assert_eq!(homes.export(None, &live(&[])), Err(Errno::ECANCELED));
}

#[test]
fn an_object_that_the_driver_does_not_export_refuses_every_export() {
    let homes = homes(Some(Errno::EPERM));
    assert_eq!(
        homes.export(Some(CREATOR), &live(&[CREATOR])),
        Err(Errno::EPERM)
    );
}

#[test]
fn the_first_share_stays_and_a_second_one_ends() {
    let mut homes = homes(None);
    assert_eq!(homes.import(IMPORTER), Importing::Unshared);
    assert_eq!(homes.exported(share(5, 50)), (ShareId(5), None));
    assert_eq!(
        homes.export(Some(CREATOR), &live(&[CREATOR])),
        Ok(Exporting::Shared(ShareId(5)))
    );
    assert_eq!(
        homes.exported(share(6, 60)),
        (ShareId(5), Some(share(6, 60)))
    );
    assert_eq!(homes.import(IMPORTER), Importing::Share(ShareId(5)));
    assert_eq!(homes.import(CREATOR), Importing::Home);
    let (list, kept) = homes.into_parts();
    assert_eq!(kept, Some(share(5, 50)));
    assert_eq!(list.homes.len(), 1);
}

#[derive(Debug, PartialEq, Eq)]
enum Sent {
    Export(SessionObject, ShareId, Wait),
    Import(SessionId, ShareId, Wait),
}

#[derive(Clone, Copy)]
enum Answer {
    Done,
    Imported(u32),
    Failed(Errno),
    Unanswered(Errno),
}

struct Fake {
    homes: Homes<List, u64>,
    live: Live,
    session: Result<SessionId, Errno>,
    answers: VecDeque<Answer>,
    sent: Vec<Sent>,
    next_share: u64,
    released: Vec<(u64, SessionId, ShareId)>,
    cancelled: Vec<u64>,
    prepared: u32,
    discarded: Vec<u32>,
    out_of_memory: bool,
    racing_export: Option<Share<u64>>,
    racing_import: Option<Home<u32>>,
}

impl Fake {
    fn new(session: SessionId, answers: &[Answer]) -> Fake {
        Fake {
            homes: homes(None),
            live: live(&[CREATOR, IMPORTER, OTHER]),
            session: Ok(session),
            answers: answers.iter().copied().collect(),
            sent: Vec::new(),
            next_share: 7,
            released: Vec::new(),
            cancelled: Vec::new(),
            prepared: 100,
            discarded: Vec::new(),
            out_of_memory: false,
            racing_export: None,
            racing_import: None,
        }
    }
}

impl Backend for Fake {
    fn session(&mut self) -> Result<SessionId, Errno> {
        self.session
    }

    fn call(
        &mut self,
        request: &Request<&[u8]>,
        _: usize,
        wait: Wait,
    ) -> Result<Reply<&mut [u8]>, Errno> {
        let sent = match *request {
            Request::Export { object, share } => Sent::Export(object, share, wait),
            Request::Import { session, share } => Sent::Import(session, share, wait),
            _ => panic!("a share sends exports and imports only"),
        };
        self.sent.push(sent);
        if let Some(share) = self.racing_export.take() {
            let (_, surplus) = self.homes.exported(share);
            assert!(surplus.is_none());
        }
        if let Some(home) = self.racing_import.take() {
            self.homes.add(home).unwrap();
        }
        match self.answers.pop_front().expect("an answer for every call") {
            Answer::Done => Ok(Reply::Done),
            Answer::Imported(id) => Ok(Reply::Imported {
                object: ObjectId::new(id).unwrap(),
            }),
            Answer::Failed(errno) => Ok(Reply::Failed(errno)),
            Answer::Unanswered(errno) => Err(errno),
        }
    }

    fn wake(&mut self) {
        panic!("a share writes no user fence");
    }
}

impl Sharing for Fake {
    type List = List;
    type Release = u64;
    type Sessions = Live;

    fn homes<T>(&mut self, f: impl FnOnce(&mut Homes<List, u64>, &Live) -> T) -> T {
        f(&mut self.homes, &self.live)
    }

    fn new_share(&mut self) -> ShareId {
        self.next_share += 1;
        ShareId(self.next_share)
    }

    fn prepare_release(&mut self) -> Result<u64, Errno> {
        if self.out_of_memory {
            return Err(Errno::ENOMEM);
        }
        Ok(self.next_share * 10)
    }

    fn release(&mut self, release: u64, exporter: SessionId, share: ShareId) {
        self.released.push((release, exporter, share));
    }

    fn cancel_release(&mut self, release: u64) {
        self.cancelled.push(release);
    }

    fn prepare_home(&mut self) -> Result<u32, Errno> {
        if self.out_of_memory {
            return Err(Errno::ENOMEM);
        }
        self.prepared += 1;
        Ok(self.prepared)
    }

    fn keep(&mut self, home: Home<u32>) -> Result<(), Errno> {
        self.homes.add(home).map_err(|_| Errno::ENOMEM)
    }

    fn discard_home(&mut self, kept: u32) {
        self.discarded.push(kept);
    }
}

#[test]
fn an_export_shares_the_host_object_once() {
    let mut fake = Fake::new(CREATOR, &[Answer::Done]);
    assert_eq!(export(&mut fake, Some(CREATOR)), Ok(ShareId(8)));
    assert_eq!(
        fake.sent,
        [Sent::Export(
            object(CREATOR, 10),
            ShareId(8),
            Wait::Interruptible
        )]
    );
    assert_eq!(export(&mut fake, Some(CREATOR)), Ok(ShareId(8)));
    assert_eq!(fake.sent.len(), 1, "a shared object is not exported again");
    assert!(fake.released.is_empty() && fake.cancelled.is_empty());
}

#[test]
fn an_export_that_the_host_refuses_ends_nothing() {
    let mut fake = Fake::new(CREATOR, &[Answer::Failed(Errno::EEXIST)]);
    assert_eq!(export(&mut fake, Some(CREATOR)), Err(Errno::EEXIST));
    assert_eq!(fake.cancelled, [80]);
    assert_eq!(fake.released, Vec::<(u64, SessionId, ShareId)>::new());
    assert_eq!(fake.homes.import(IMPORTER), Importing::Unshared);
}

#[test]
fn an_export_without_its_reply_ends_the_share_that_the_host_may_have_made() {
    let mut fake = Fake::new(CREATOR, &[Answer::Unanswered(Errno::EINTR)]);
    assert_eq!(export(&mut fake, Some(CREATOR)), Err(Errno::EINTR));
    assert_eq!(fake.released, [(80, CREATOR, ShareId(8))]);
    assert_eq!(fake.homes.import(IMPORTER), Importing::Unshared);
    let mut fake = Fake::new(CREATOR, &[Answer::Imported(3)]);
    assert_eq!(export(&mut fake, Some(CREATOR)), Err(Errno::EIO));
    assert_eq!(fake.released, [(80, CREATOR, ShareId(8))]);
}

#[test]
fn an_export_that_another_one_overtook_ends_its_own_share() {
    let mut fake = Fake::new(CREATOR, &[Answer::Done]);
    fake.racing_export = Some(share(4, 40));
    assert_eq!(export(&mut fake, Some(CREATOR)), Ok(ShareId(4)));
    assert_eq!(fake.released, [(80, CREATOR, ShareId(8))]);
}

#[test]
fn an_export_without_memory_or_a_live_home_sends_nothing() {
    let mut fake = Fake::new(CREATOR, &[]);
    fake.out_of_memory = true;
    assert_eq!(export(&mut fake, Some(CREATOR)), Err(Errno::ENOMEM));
    fake.out_of_memory = false;
    fake.live = live(&[]);
    assert_eq!(export(&mut fake, Some(CREATOR)), Err(Errno::ECANCELED));
    assert_eq!(fake.sent, Vec::<Sent>::new());
}

#[test]
fn an_import_gives_the_object_a_home_in_the_session_of_the_file() {
    let mut fake = Fake::new(IMPORTER, &[Answer::Imported(20)]);
    assert_eq!(fake.homes.exported(share(5, 50)), (ShareId(5), None));
    assert_eq!(import(&mut fake), Ok(()));
    assert_eq!(
        fake.sent,
        [Sent::Import(IMPORTER, ShareId(5), Wait::Killable)]
    );
    assert_eq!(
        fake.homes.id(Some(IMPORTER)),
        Ok(ObjectId::new(20).unwrap())
    );
    assert_eq!(fake.homes.home(IMPORTER).map(|home| home.kept), Some(101));
    assert_eq!(import(&mut fake), Ok(()));
    assert_eq!(fake.sent.len(), 1, "a session imports an object once");
}

#[test]
fn the_file_that_created_an_object_imports_nothing() {
    let mut fake = Fake::new(CREATOR, &[]);
    assert_eq!(import(&mut fake), Ok(()));
    assert_eq!(fake.sent, Vec::<Sent>::new());
}

#[test]
fn an_import_of_an_unshared_object_shares_it_first() {
    let mut fake = Fake::new(IMPORTER, &[Answer::Done, Answer::Imported(20)]);
    assert_eq!(import(&mut fake), Ok(()));
    assert_eq!(
        fake.sent,
        [
            Sent::Export(object(CREATOR, 10), ShareId(8), Wait::Interruptible),
            Sent::Import(IMPORTER, ShareId(8), Wait::Killable),
        ]
    );
    let mut refused = Fake::new(IMPORTER, &[]);
    refused.homes.export_refused = Some(Errno::EPERM);
    assert_eq!(import(&mut refused), Err(Errno::EPERM));
    assert_eq!(refused.sent, Vec::<Sent>::new());
}

#[test]
fn an_import_that_fails_keeps_no_home() {
    for (answer, failed) in [
        (Answer::Failed(Errno::ENOENT), Errno::ENOENT),
        (Answer::Unanswered(Errno::EINTR), Errno::EINTR),
        (Answer::Done, Errno::EIO),
    ] {
        let mut fake = Fake::new(IMPORTER, &[answer]);
        assert_eq!(fake.homes.exported(share(5, 50)), (ShareId(5), None));
        assert_eq!(import(&mut fake), Err(failed));
        assert_eq!(fake.discarded, [101]);
        assert_eq!(fake.homes.id(Some(IMPORTER)), Err(Errno::EINVAL));
    }
}

#[test]
fn an_import_that_another_one_into_the_session_overtook_succeeds_once_that_one_has_its_home() {
    let mut fake = Fake::new(IMPORTER, &[Answer::Failed(Errno::EEXIST)]);
    assert_eq!(fake.homes.exported(share(5, 50)), (ShareId(5), None));
    fake.racing_import = Some(Home {
        object: object(IMPORTER, 20),
        kept: 9,
    });
    assert_eq!(import(&mut fake), Ok(()));
    assert_eq!(fake.discarded, [101]);
    let mut fake = Fake::new(IMPORTER, &[Answer::Failed(Errno::EEXIST)]);
    assert_eq!(fake.homes.exported(share(5, 50)), (ShareId(5), None));
    assert_eq!(import(&mut fake), Err(Errno::EAGAIN));
}

#[test]
fn an_import_without_a_session_or_memory_sends_nothing() {
    let mut fake = Fake::new(IMPORTER, &[]);
    assert_eq!(fake.homes.exported(share(5, 50)), (ShareId(5), None));
    fake.session = Err(Errno::ECANCELED);
    assert_eq!(import(&mut fake), Err(Errno::ECANCELED));
    fake.session = Ok(IMPORTER);
    fake.out_of_memory = true;
    assert_eq!(import(&mut fake), Err(Errno::ENOMEM));
    assert_eq!(fake.sent, Vec::<Sent>::new());
}
