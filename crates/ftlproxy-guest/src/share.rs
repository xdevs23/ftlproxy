// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The objects that the files of a device share.
//!
//! A guest object has a host object in every session whose file has a handle of it: its homes.
//! The file that creates the object gives it its first home. [`export`] shares the host object
//! under an id that the guest chooses before the object leaves its file as a dma-buf, and
//! [`import`] gives the object a home in the session of every other file that gets a handle of it.
//! A call of a file names the object by the id of its home in the session of the file. As the
//! object goes, the guest closes every home and ends the share.
//!
//! Two exports of one object may run at the same time: the share of the first to return stays,
//! and the other is ended again. Two imports into one session may as well: the host gives the
//! session one object, and refuses the other with `EEXIST`, which fails it with `EAGAIN` until the
//! object has the home of the first.

use core::ops::Deref;

use ftlproxy_wire::session::ObjectId;
use ftlproxy_wire::{
    Errno, OutOfMemory, REPLY_LEN, Reply, Request, SessionId, SessionObject, ShareId,
};

use crate::{Backend, Wait};

/// A host object of a guest object, with what the guest keeps for it until it closes it.
#[derive(Debug, PartialEq, Eq)]
pub struct Home<K> {
    /// The host object, by its session and its id there.
    pub object: SessionObject,
    /// What the guest keeps for it.
    pub kept: K,
}

/// The share of the host object of a guest object.
#[derive(Debug, PartialEq, Eq)]
pub struct Share<R> {
    /// The id that the guest chose for it.
    pub id: ShareId,
    /// The session whose host object it shares.
    pub exporter: SessionId,
    /// What ends it.
    pub release: R,
}

/// The list of the homes of an object, which the embedding provides: a kernel vector in the
/// module, a `Vec` in tests.
pub trait HomeList: Deref<Target = [Home<Self::Kept>]> {
    /// What the guest keeps for each home.
    type Kept;

    /// # Errors
    ///
    /// Fails without memory for the home, which it returns.
    fn push(&mut self, home: Home<Self::Kept>) -> Result<(), (OutOfMemory, Home<Self::Kept>)>;
}

/// The sessions that the host has.
pub trait Liveness {
    /// Whether the host has `session`.
    fn live(&self, session: SessionId) -> bool;
}

/// The homes of one guest object, and its share.
#[derive(Debug)]
pub struct Homes<L, R> {
    list: L,
    share: Option<Share<R>>,
    export_refused: Option<Errno>,
}

/// What an export of an object takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exporting {
    /// Nothing: the object has the share.
    Shared(ShareId),
    /// An export of the host object.
    From(SessionObject),
}

/// What an import of an object into a session takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Importing {
    /// Nothing: the object has a home in the session.
    Home,
    /// An import of the share.
    Share(ShareId),
    /// An export before the import.
    Unshared,
}

impl<L: HomeList, R> Homes<L, R> {
    /// The homes of an object that has none yet, in `list`, which is empty. The driver refuses
    /// to export the object with `export_refused`, if it refuses.
    pub fn new(list: L, export_refused: Option<Errno>) -> Self {
        Homes {
            list,
            share: None,
            export_refused,
        }
    }

    /// # Errors
    ///
    /// Fails with `EINVAL` when the object has no home in `session`.
    pub fn id(&self, session: Option<SessionId>) -> Result<ObjectId, Errno> {
        let session = session.ok_or(Errno::EINVAL)?;
        self.home(session)
            .map(|home| home.object.object)
            .ok_or(Errno::EINVAL)
    }

    /// The home of the object in `session` if it has one, and else its first home in a session
    /// that the host has.
    pub fn home_for(
        &self,
        session: Option<SessionId>,
        sessions: &(impl Liveness + ?Sized),
    ) -> Option<SessionObject> {
        let own = session.and_then(|session| self.home(session));
        own.map(|home| home.object).or_else(|| self.live(sessions))
    }

    /// The first home of the object in a session that the host has.
    pub fn live(&self, sessions: &(impl Liveness + ?Sized)) -> Option<SessionObject> {
        let mut objects = self.list.iter().map(|home| home.object);
        objects.find(|object| sessions.live(object.session))
    }

    /// The sessions in which the object has a home.
    pub fn sessions(&self) -> impl Iterator<Item = SessionId> + '_ {
        self.list.iter().map(|home| home.object.session)
    }

    /// # Errors
    ///
    /// Fails without memory for the home, which it returns.
    pub fn add(&mut self, home: Home<L::Kept>) -> Result<(), (OutOfMemory, Home<L::Kept>)> {
        self.list.push(home)
    }

    /// # Errors
    ///
    /// Fails with the error number with which the driver refuses to export the object, and with
    /// `ECANCELED` when no home of the object is in a session that the host has.
    pub fn export(
        &self,
        from: Option<SessionId>,
        sessions: &(impl Liveness + ?Sized),
    ) -> Result<Exporting, Errno> {
        if let Some(refused) = self.export_refused {
            return Err(refused);
        }
        if let Some(share) = &self.share {
            return Ok(Exporting::Shared(share.id));
        }
        let from = from.and_then(|session| self.home(session));
        let live = from
            .map(|home| home.object)
            .filter(|object| sessions.live(object.session));
        live.or_else(|| self.live(sessions))
            .map(Exporting::From)
            .ok_or(Errno::ECANCELED)
    }

    /// Records `share`, which the host made, and returns the share of the object with the share
    /// that ends again: `share` when the object has another one already.
    pub fn exported(&mut self, share: Share<R>) -> (ShareId, Option<Share<R>>) {
        match &self.share {
            Some(kept) => (kept.id, Some(share)),
            None => (self.share.insert(share).id, None),
        }
    }

    /// What an import of the object into `session` takes.
    pub fn import(&self, session: SessionId) -> Importing {
        if self.home(session).is_some() {
            return Importing::Home;
        }
        match &self.share {
            Some(share) => Importing::Share(share.id),
            None => Importing::Unshared,
        }
    }

    /// The homes of the object and its share, which the guest ends as the object goes.
    pub fn into_parts(self) -> (L, Option<Share<R>>) {
        (self.list, self.share)
    }

    fn home(&self, session: SessionId) -> Option<&Home<L::Kept>> {
        self.list.iter().find(|home| home.object.session == session)
    }
}

/// What sharing one object takes from the module, besides the calls of the file that the share
/// is for.
pub trait Sharing: Backend {
    /// The homes of the object.
    type List: HomeList;
    /// What ends a share.
    type Release;
    /// The sessions of the link.
    type Sessions: Liveness + ?Sized;

    /// Runs `f` on the homes of the object, which nothing else changes meanwhile, with the sessions
    /// of the link.
    fn homes<T>(
        &mut self,
        f: impl FnOnce(&mut Homes<Self::List, Self::Release>, &Self::Sessions) -> T,
    ) -> T;

    /// An id that no other share of the device has.
    fn new_share(&mut self) -> ShareId;

    /// # Errors
    ///
    /// Fails with `ENOMEM` without memory for the release.
    fn prepare_release(&mut self) -> Result<Self::Release, Errno>;

    /// Ends the share `share` of `exporter` with `release`, without a wait for the reply.
    fn release(&mut self, release: Self::Release, exporter: SessionId, share: ShareId);

    /// Drops `release`, which ends no share.
    fn cancel_release(&mut self, release: Self::Release);

    /// # Errors
    ///
    /// Fails with `ENOMEM` without memory for what the guest keeps for a home.
    fn prepare_home(&mut self) -> Result<<Self::List as HomeList>::Kept, Errno>;

    /// # Errors
    ///
    /// Fails with `ENOMEM` when the object cannot keep `home`, whose host object it then closes.
    fn keep(&mut self, home: Home<<Self::List as HomeList>::Kept>) -> Result<(), Errno>;

    /// Drops `kept`, which no home got.
    fn discard_home(&mut self, kept: <Self::List as HomeList>::Kept);
}

/// Shares the host object of the object, unless the object has a share already, and returns the
/// share. The export goes from the home of `from` if the host has that session.
///
/// # Errors
///
/// Fails with the error number with which the driver refuses to export the object, with
/// `ECANCELED` without a home in a session that the host has, with `ENOMEM`, and with the error
/// number of the host or of a signal that ended the wait for the reply.
pub fn export<S: Sharing>(sharing: &mut S, from: Option<SessionId>) -> Result<ShareId, Errno> {
    let exporting = sharing.homes(|homes, sessions| homes.export(from, sessions))?;
    let object = match exporting {
        Exporting::Shared(share) => return Ok(share),
        Exporting::From(object) => object,
    };
    let id = sharing.new_share();
    let release = sharing.prepare_release()?;
    let request = Request::Export { object, share: id };
    let answer = sharing
        .call(&request, REPLY_LEN, Wait::Interruptible)
        .map(|reply| match reply {
            Reply::Done => Answer::Done,
            Reply::Failed(errno) => Answer::Refused(errno),
            _ => Answer::Unexpected,
        });
    match answer {
        Ok(Answer::Done) => {}
        Ok(Answer::Refused(refused)) => {
            sharing.cancel_release(release);
            return Err(refused);
        }
        Ok(Answer::Unexpected) => {
            sharing.release(release, object.session, id);
            return Err(Errno::EIO);
        }
        Err(unanswered) => {
            sharing.release(release, object.session, id);
            return Err(unanswered);
        }
    }
    let share = Share {
        id,
        exporter: object.session,
        release,
    };
    let (kept, surplus) = sharing.homes(|homes, _| homes.exported(share));
    if let Some(surplus) = surplus {
        sharing.release(surplus.release, surplus.exporter, surplus.id);
    }
    Ok(kept)
}

/// Gives the object a home in the session of the file, unless it has one there already. An
/// object without a share is shared first.
///
/// # Errors
///
/// Fails as [`export`] does, with `EAGAIN` while another import into the session runs, with
/// `ENOMEM`, and with the error number of the host or of a signal that ended the wait for the
/// reply, which ends the session of the file.
pub fn import<S: Sharing>(sharing: &mut S) -> Result<(), Errno> {
    let session = sharing.session()?;
    let share = match sharing.homes(|homes, _| homes.import(session)) {
        Importing::Home => return Ok(()),
        Importing::Share(share) => share,
        Importing::Unshared => export(sharing, None)?,
    };
    let kept = sharing.prepare_home()?;
    let request = Request::Import { session, share };
    let answer = sharing
        .call(&request, REPLY_LEN, Wait::Killable)
        .map(|reply| match reply {
            Reply::Imported { object } => Ok(object),
            Reply::Failed(errno) => Err(errno),
            _ => Err(Errno::EIO),
        });
    let object = match answer {
        Ok(Ok(object)) => object,
        Ok(Err(Errno::EEXIST)) => {
            sharing.discard_home(kept);
            return match sharing.homes(|homes, _| homes.import(session)) {
                Importing::Home => Ok(()),
                Importing::Share(_) | Importing::Unshared => Err(Errno::EAGAIN),
            };
        }
        Ok(Err(errno)) | Err(errno) => {
            sharing.discard_home(kept);
            return Err(errno);
        }
    };
    let object = SessionObject { session, object };
    sharing.keep(Home { object, kept })
}

enum Answer {
    Done,
    Refused(Errno),
    Unexpected,
}

#[cfg(test)]
mod tests;
