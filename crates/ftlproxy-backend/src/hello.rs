// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::{Identity, Reply, RequestId};

use crate::delivery::{Outgoing, Rings};
use crate::shared::Chain;

pub trait HelloReplies: Send + Sync {
    fn pass(&self, answer: Answer);
}

pub struct Immediate;

impl HelloReplies for Immediate {
    fn pass(&self, answer: Answer) {
        let _sent_either_way = answer.send();
    }
}

pub struct Answer {
    unsent: UnsentAnswer,
    rings: Rings,
}

pub(crate) struct UnsentAnswer {
    reply: Outgoing,
    identity: bool,
}

pub enum Sent {
    Identity,
    NoIdentity,
}

impl Answer {
    pub(crate) fn new(
        generation: u64,
        chain: Chain,
        id: RequestId,
        identity: Identity<Vec<u8>>,
        rings: &Rings,
    ) -> Answer {
        let reply = Ok(Reply::Identity(identity));
        let (reply, identity) = rings.shared.outgoing(generation, chain, id, reply);
        UnsentAnswer { reply, identity }.with_rings(rings)
    }

    #[must_use]
    pub fn send(self) -> Sent {
        let Answer { unsent, rings } = self;
        let UnsentAnswer { reply, identity } = unsent;
        let waiting = lock(&rings.shared.waiting_replies);
        match rings.deliver(&waiting, reply) {
            Ok(true) if identity => Sent::Identity,
            Ok(_) => Sent::NoIdentity,
            Err(reply) => {
                lock(&rings.shared.waiting_answers).push(UnsentAnswer { reply, identity });
                Sent::NoIdentity
            }
        }
    }
}

impl UnsentAnswer {
    pub(crate) fn with_rings(self, rings: &Rings) -> Answer {
        Answer {
            unsent: self,
            rings: rings.clone(),
        }
    }
}
