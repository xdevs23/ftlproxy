// SPDX-License-Identifier: GPL-3.0-only

use std::sync::{Arc, Mutex};

use ftlproxy_executor::CallError;
use ftlproxy_mutex_lock::lock;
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

/// Guest pages that the executor mirrors. The residents of the object in every session that
/// shares it share the record of the bytes that the executor and the guest last exchanged, so that
/// a change that one session brings over is no change for the other.
struct Mirror {
    size: u64,
    runs: Arc<Runs>,
    written: Arc<Mutex<Written>>,
}

impl Mirror {
    fn new(memory: &GuestMemoryMmap, size: u64, runs: Vec<PageRun>) -> Result<Mirror, Errno> {
        pages::check(memory, &runs)?;
        Ok(Mirror {
            size,
            runs: Arc::new(Runs::new(runs)),
            written: Arc::new(Mutex::new(Written::zeroed(size)?)),
        })
    }
}

impl Resident for Mirror {
    fn size(&self) -> u64 {
        self.size
    }

    fn executor_form(&mut self) -> ExecutorForm<'_> {
        ExecutorForm::Synced(self)
    }

    fn share(&self) -> Result<Box<dyn Resident>, Errno> {
        Ok(Box::new(Mirror {
            size: self.size,
            runs: self.runs.clone(),
            written: self.written.clone(),
        }))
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
        lock(&self.written).write_changed(id, &mut pages, write)
    }

    fn written(&mut self, at: usize, bytes: &[u8]) {
        lock(&self.written).written(at, bytes);
    }

    fn compared_len(&self) -> u64 {
        lock(&self.written).bytes().len() as u64
    }

    fn apply(&mut self, memory: &GuestMemoryMmap, changed: Changed) -> Result<(), Errno> {
        let mut pages = Pages {
            runs: &self.runs,
            memory,
        };
        lock(&self.written).apply(changed, &mut pages)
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
