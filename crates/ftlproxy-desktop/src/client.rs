// SPDX-License-Identifier: GPL-3.0-only

mod watch;
mod window;

use serde::{Deserialize, Serialize};

pub(crate) use self::watch::{Client, WatchError};
pub(crate) use self::window::run;
use crate::scene::{Size, State};

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub(crate) enum Event {
    Focused,
    Presented { size: Size, state: State },
}
