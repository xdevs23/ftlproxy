// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::ops::Range as Span;

use ftlproxy_backend_objects::{Bind, BindContext, Rewritten};
use ftlproxy_core::walk::Binding;
use ftlproxy_executor::{GpuAccess, MemoryChange, MemoryRun};
use ftlproxy_host_driver::bind::{GuestBindRewrite, GuestRamObjects, MemoryMap, RewrittenBind};
use ftlproxy_residency::pages::{self, guest_mapping};
use ftlproxy_residency::{ExecutorForm, New, Residency, Resident, Runs};
use ftlproxy_vm::{Bindings, Mapping};
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{ObjectId, SessionVm};
use vm_memory::GuestMemoryMmap;

pub struct Direct<V> {
    rewrite: V,
}

impl<V> Direct<V> {
    pub fn new(rewrite: V) -> Direct<V> {
        Direct { rewrite }
    }
}

impl<V: Send + Sync> Residency for Direct<V> {
    fn resident(&self, new: New, memory: &GuestMemoryMmap) -> Result<Box<dyn Resident>, Errno> {
        Ok(match new {
            New::GuestRam { size, runs } => {
                pages::check(memory, &runs)?;
                Box::new(Guest {
                    size,
                    runs: Runs::new(runs),
                })
            }
            New::Host { size } => Box::new(Host(size)),
        })
    }
}

struct Host(u64);

impl Resident for Host {
    fn size(&self) -> u64 {
        self.0
    }

    fn executor_form(&mut self) -> ExecutorForm<'_> {
        ExecutorForm::Object
    }

    fn share(&self) -> Result<Box<dyn Resident>, Errno> {
        Ok(Box::new(Host(self.0)))
    }
}

struct Guest {
    size: u64,
    runs: Runs,
}

impl Resident for Guest {
    fn size(&self) -> u64 {
        self.size
    }

    fn executor_form(&mut self) -> ExecutorForm<'_> {
        ExecutorForm::GuestPages(&self.runs)
    }

    fn share(&self) -> Result<Box<dyn Resident>, Errno> {
        Ok(Box::new(Guest {
            size: self.size,
            runs: self.runs.clone(),
        }))
    }
}

impl<V: GuestBindRewrite + Send + Sync> Bind for Direct<V> {
    fn rewrite(
        &self,
        args: &[u8],
        segments: &[u8],
        vm: SessionVm,
        context: BindContext<'_>,
    ) -> Result<Rewritten, Errno> {
        let BindContext {
            recorded,
            memory,
            usage,
            residents,
        } = context;
        let mut pending = usage.bindings(vm);
        pending.reserve(recorded.len()).map_err(|_| Errno::ENOMEM)?;
        let mut objects = BindOfGuestRam {
            recorded,
            finished: 0,
            pending,
            memory,
            residents,
            changes: Vec::new(),
        };
        let rewritten = self
            .rewrite
            .rewrite_guest_bind(args, segments, &mut objects)?;
        let finished_every_recorded_operation = objects.finished == recorded.len();
        if !finished_every_recorded_operation {
            return Err(Errno::EIO);
        }
        Ok(match rewritten {
            RewrittenBind::Ioctl { args, segments } => Rewritten::Ioctl {
                args,
                segments,
                changes: objects.changes,
            },
            RewrittenBind::MemoryOnly { args } => Rewritten::MemoryOnly {
                args,
                changes: objects.changes,
            },
        })
    }
}

struct BindOfGuestRam<'a> {
    recorded: &'a [(Option<ObjectId>, Binding)],
    finished: usize,
    pending: Bindings<Vec<Mapping<ObjectId>>>,
    memory: &'a GuestMemoryMmap,
    residents: &'a mut HashMap<ObjectId, Box<dyn Resident>>,
    changes: Vec<MemoryChange>,
}

impl GuestRamObjects for BindOfGuestRam<'_> {
    fn is_in_guest_ram(&mut self, object: ObjectId) -> bool {
        guest_runs(self.residents, object).is_some()
    }

    fn map_pages(
        &mut self,
        object: ObjectId,
        offset: u64,
        range: u64,
        addr: u64,
        read_only: bool,
        executable: bool,
    ) -> Result<Vec<MemoryMap>, Errno> {
        let pages = guest_runs(self.residents, object).ok_or(Errno::EINVAL)?;
        let runs = memory_runs(pages, self.memory, offset, range, addr)?;
        let maps = runs
            .iter()
            .map(|run| {
                let start = run.memory.as_ptr().addr() + run.offset;
                let len = u64::try_from(run.len).map_err(|_| Errno::EINVAL)?;
                // SAFETY: a bind of a map of this process is the only way for the GPU to reach the
                // pages of guest RAM in place. The run lies within a mapping of guest RAM that its
                // region owns, and that the backend maps readable and writable. The run goes into
                // the changes of the rewritten bind, and the in-process session that runs the bind
                // checks each run for the access of its operation and retains its region for as
                // long as the VM maps a part of the range of the run, as `BindCall` requires.
                Ok(unsafe { MemoryMap::new(start, run.addr, len, read_only, executable) })
            })
            .collect::<Result<_, Errno>>()?;
        let access = GpuAccess::new(read_only, executable);
        self.changes.extend(
            runs.into_iter()
                .map(|run| MemoryChange::Map { run, access }),
        );
        Ok(maps)
    }

    fn mapped_spans(&mut self, object: ObjectId) -> Vec<Span<u64>> {
        self.pending
            .mappings()
            .iter()
            .filter(|mapping| mapping.object == Some(object))
            .map(|mapping| mapping.start..mapping.end)
            .collect()
    }

    fn unmap(&mut self, span: Span<u64>) {
        self.changes.push(MemoryChange::Unmap(span));
    }

    fn finish_operation(&mut self) -> Result<(), Errno> {
        if let Some(&(object, binding)) = self.recorded.get(self.finished) {
            self.pending
                .apply(object, binding)
                .map_err(|_| Errno::ENOMEM)?;
        }
        self.finished += 1;
        Ok(())
    }
}

fn guest_runs(residents: &mut HashMap<ObjectId, Box<dyn Resident>>, id: ObjectId) -> Option<&Runs> {
    match residents.get_mut(&id)?.executor_form() {
        ExecutorForm::GuestPages(runs) => Some(runs),
        _ => None,
    }
}

fn memory_runs(
    pages: &Runs,
    memory: &GuestMemoryMmap,
    offset: u64,
    len: u64,
    gpu: u64,
) -> Result<Vec<MemoryRun>, Errno> {
    let offset = usize::try_from(offset).map_err(|_| Errno::EINVAL)?;
    let len = usize::try_from(len).map_err(|_| Errno::EINVAL)?;
    let places = pages.places(offset, len)?;
    let mut runs = Vec::new();
    for (addr, part) in places {
        let mut done = 0;
        while done < part.len() {
            let at = addr + done as u64;
            let (mapping, offset) = guest_mapping(memory, at, 1)?;
            let left = mapping.size() - offset;
            let piece = left.min(part.len() - done);
            runs.push(MemoryRun {
                addr: gpu + (part.start + done) as u64,
                len: piece,
                memory: mapping,
                offset,
            });
            done += piece;
        }
    }
    Ok(runs)
}

#[cfg(test)]
mod tests;
