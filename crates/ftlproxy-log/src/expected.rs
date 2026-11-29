// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;

use ftlproxy_core::EngineClass;
use serde::{Deserialize, Serialize};

use crate::event::{CallQueue, Event, Requested};

#[must_use]
pub fn queue_engines<'a>(events: impl IntoIterator<Item = &'a Event>) -> Vec<Option<EngineClass>> {
    let mut engines = HashMap::new();
    let engine_of = |event: &Event| match event {
        Event::Call {
            queue: Some(CallQueue::Created { id, engine }),
            ..
        } => {
            let _replaced = engines.insert(*id, *engine);
            Some(*engine)
        }
        Event::Call {
            queue: Some(CallQueue::Submitted { id }),
            ..
        } => engines.get(id).copied(),
        _ => None,
    };
    events.into_iter().map(engine_of).collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum Expected {
    Call {
        nr: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        engine: Option<EngineClass>,
    },
    Request(Requested),
    SessionClosed,
}

impl Expected {
    #[must_use]
    pub fn matches(&self, event: &Event, queue_engine: Option<EngineClass>) -> bool {
        match (self, event) {
            (Expected::Call { nr, engine }, Event::Call { nr: ran, errno, .. }) => {
                let on_engine = engine.is_none_or(|engine| queue_engine == Some(engine));
                nr == ran && errno.is_none() && on_engine
            }
            (
                Expected::Request(request),
                Event::Request {
                    request: ran,
                    errno,
                    ..
                },
            ) => request == ran && errno.is_none(),
            (Expected::SessionClosed, Event::SessionClosed { .. }) => true,
            _ => false,
        }
    }
}
