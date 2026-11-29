// SPDX-License-Identifier: GPL-3.0-only

use ftlproxy_executor::CallError;
use ftlproxy_residency::pages;
use ftlproxy_residency::written::{GuestBytes, Written};
use ftlproxy_residency::{
    Changed, ExecutorForm, New, Residency, Resident, Runs, Synced, WriteBack,
};
use ftlproxy_wire::Errno;
use ftlproxy_wire::pages::PageRun;
use ftlproxy_wire::session::ObjectId;
use vm_memory::{Bytes, GuestAddress, GuestMemoryMmap};

use crate::copied::Copied;

pub struct Mirrored;

impl Residency for Mirrored {
    fn resident(&self, new: New, memory: &GuestMemoryMmap) -> Result<Box<dyn Resident>, Errno> {
        Ok(match new {
            New::GuestRam { size, runs } => Box::new(Mirror::new(memory, size, runs)?),
            New::Host { size } => Box::new(Copied::new(size)),
        })
    }
}

struct Mirror {
    runs: Runs,
    written: Written,
}

impl Mirror {
    fn new(memory: &GuestMemoryMmap, size: u64, runs: Vec<PageRun>) -> Result<Mirror, Errno> {
        pages::check(memory, &runs)?;
        Ok(Mirror {
            runs: Runs::new(runs),
            written: Written::zeroed(size)?,
        })
    }
}

impl Resident for Mirror {
    fn executor_form(&mut self) -> ExecutorForm<'_> {
        ExecutorForm::Synced(self)
    }
}

impl Synced for Mirror {
    fn write_back(
        &mut self,
        memory: &GuestMemoryMmap,
        id: ObjectId,
        write: &mut WriteBack,
    ) -> Result<(), CallError> {
        let mut pages = Pages {
            runs: &self.runs,
            memory,
        };
        self.written.write_changed(id, &mut pages, write)
    }

    fn written(&mut self, at: usize, bytes: &[u8]) {
        self.written.written(at, bytes);
    }

    fn compared_len(&self) -> u64 {
        self.written.bytes().len() as u64
    }

    fn apply(&mut self, memory: &GuestMemoryMmap, changed: Changed) -> Result<(), Errno> {
        let mut pages = Pages {
            runs: &self.runs,
            memory,
        };
        self.written.apply(changed, &mut pages)
    }
}

struct Pages<'a> {
    runs: &'a Runs,
    memory: &'a GuestMemoryMmap,
}

impl GuestBytes for Pages<'_> {
    fn read(&mut self, at: usize, bytes: &mut [u8]) -> Result<(), Errno> {
        for (addr, part) in self.runs.places(at, bytes.len())? {
            self.memory
                .read_slice(&mut bytes[part], GuestAddress(addr))
                .map_err(|_| Errno::EFAULT)?;
        }
        Ok(())
    }

    fn write(&mut self, at: usize, bytes: &[u8]) -> Result<(), Errno> {
        for (addr, part) in self.runs.places(at, bytes.len())? {
            self.memory
                .write_slice(&bytes[part], GuestAddress(addr))
                .map_err(|_| Errno::EFAULT)?;
        }
        Ok(())
    }
}
