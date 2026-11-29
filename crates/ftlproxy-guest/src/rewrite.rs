// SPDX-License-Identifier: GPL-2.0-only OR GPL-3.0-only

//! The rewrites of the guest: the correction of data with facts that only the guest has.
//! [`Rewrite`] describes one, and this module runs it.
//!
//! A rewrite applies to the data of the call, its first segment, and only when the call has
//! data.

use ftlproxy_core::driver::Rewrite;
use ftlproxy_core::rewrite::{Bracket, ClockId, SystemMemory};
use ftlproxy_wire::Errno;
use ftlproxy_wire::segment::Segments;

use crate::Facts;

pub(crate) fn pick_clock(rewrite: &Rewrite, sent: &mut [u8]) -> Result<Option<ClockId>, Errno> {
    let Rewrite::Timed { pick, .. } = rewrite else {
        return Ok(None);
    };
    let Some(data) = Segments::new(sent).next() else {
        return Ok(None);
    };
    let data = data.map_err(|_| Errno::EIO)?;
    pick(data).map(Some).ok_or(Errno::EINVAL)
}

pub(crate) fn apply(
    rewrite: &Rewrite,
    returned: &mut [u8],
    facts: &dyn Facts,
    clock: Option<Bracket>,
) -> Result<(), Errno> {
    let Some(data) = Segments::new(returned).next() else {
        return Ok(());
    };
    let data = data.map_err(|_| Errno::EIO)?;
    let applied = match rewrite {
        Rewrite::SystemMemory(with_memory) => {
            let system = SystemMemory {
                total: facts.ram(),
                used: facts.ram_used(),
            };
            with_memory(data, system)
        }
        Rewrite::Timed {
            apply: with_clock, ..
        } => with_clock(data, clock.ok_or(Errno::EIO)?),
    };
    applied.map_err(|_| Errno::EIO)
}
