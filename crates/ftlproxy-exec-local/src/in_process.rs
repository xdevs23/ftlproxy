// SPDX-License-Identifier: GPL-3.0-only

use std::collections::{BTreeMap, HashMap};
use std::num::NonZeroU64;
use std::ops::Range as Span;
use std::sync::Arc;
use std::{mem, slice};

use ftlproxy_executor::{
    BindCall, CallError, CallOutcome, FileMapping, GpuAccess, InProcess, MemoryBind, MemoryChange,
    MemoryError, MemoryRun, MemoryWatch, ObjectFile, ObjectFileError, RunFault, whole_pages,
};
use ftlproxy_host_driver::bind::{BindError, MemoryBindError, MemoryBinder, MemoryMap};
use ftlproxy_host_driver::{HostVendorDriver, Mapped, Node};
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{Executed, ObjectId, SessionVm, Watch};
use vm_memory::{Bytes, MmapRegion, VolatileMemory};

use super::call::{
    CallInput, MemoryRequest, execute_with_memory_deferred, execute_with_memory_sync,
};
use super::{LocalSession, file_mapping};

impl<V: HostVendorDriver> InProcess for LocalSession<V> {
    fn bind_memory(&mut self, request: MemoryBind) -> Result<(), MemoryError> {
        let MemoryBind { vm, runs, access } = request;
        let id = self.vm(vm)?;
        if runs.is_empty() {
            return Ok(());
        }
        let page = self.state.page;
        let maps = runs
            .iter()
            .enumerate()
            .map(|(index, run)| {
                let fault = |fault| MemoryError::Run { run: index, fault };
                // SAFETY: the session retains the region of each run for as long as the VM maps a
                // part of the range of the run, which `BoundMemory` records.
                unsafe { memory_map(run, access, page) }.map_err(fault)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let state = &mut self.state;
        match state.memory.bind(id, &maps) {
            Ok(()) => drop(state.memory.record(id, runs)),
            Err(MemoryBindError::Bind(BindError::Unfinished(_))) => {
                state.memory.retain_unknown(id, runs);
                state.mark_lost();
                return Err(MemoryError::Lost);
            }
            Err(error) => return Err(MemoryError::Bind(error)),
        }
        Ok(())
    }

    fn bind_call(&mut self, call: BindCall<'_>) -> Result<Executed<Vec<u8>>, CallError> {
        if self.lost() {
            return Err(CallError::Lost);
        }
        let request = memory_request(call.vm, call.changes);
        let input = CallInput {
            nr: call.nr,
            args: call.args,
            segments: call.segments,
            max_return_segments: call.max_return_segments,
        };
        let outcome = execute_with_memory_sync(&self.vendor, input, &mut self.state, Some(request))
            .map_err(CallError::from);
        if matches!(outcome, Err(CallError::Lost)) {
            self.state.mark_lost();
        }
        outcome
    }

    fn bind_call_deferred(&mut self, call: BindCall<'_>) -> Result<CallOutcome, CallError> {
        if self.lost() {
            return Err(CallError::Lost);
        }
        let request = memory_request(call.vm, call.changes);
        let input = CallInput {
            nr: call.nr,
            args: call.args,
            segments: call.segments,
            max_return_segments: call.max_return_segments,
        };
        let outcome =
            execute_with_memory_deferred(&self.vendor, input, &mut self.state, Some(request))
                .map_err(CallError::from);
        if matches!(outcome, Err(CallError::Lost)) {
            self.state.mark_lost();
        }
        outcome
    }

    fn watch_memory(&mut self, watch: Watch, memory: MemoryWatch) -> Result<(), CallError> {
        if self.lost() {
            return Err(CallError::Lost);
        }
        let state = &self.state;
        let queue = watch
            .queue
            .map(|id| state.queue_handle(id).map(|handle| (id, handle)))
            .transpose()?;
        let mapping = Arc::new(ProcessMapping {
            memory: memory.memory,
            offset: memory.offset,
        });
        self.watches
            .start(Watch { offset: 0, ..watch }, queue, mapping, 8)
            .map_err(Into::into)
    }

    fn unbind(&mut self, vm: SessionVm, addr: u64, len: u64) -> Result<(), MemoryError> {
        let id = self.vm(vm)?;
        let span = whole_pages(addr, len, self.state.page).ok_or(MemoryError::UnbindRange)?;
        let state = &mut self.state;
        match state.memory.unbind(id, slice::from_ref(&span)) {
            Ok(()) => {
                drop(state.memory.release(id, &span));
                Ok(())
            }
            Err(error @ BindError::Unfinished(_)) => {
                state.mark_lost();
                Err(MemoryError::Unbind(error))
            }
            Err(error) => Err(MemoryError::Unbind(error)),
        }
    }

    fn object_file(&mut self, object: ObjectId) -> Result<ObjectFile, ObjectFileError> {
        if self.lost() {
            return Err(ObjectFileError::Lost);
        }
        let objects = &self.state.objects;
        let unknown = |_| ObjectFileError::UnknownObject(object);
        let handle = objects.handle(object).map_err(unknown)?;
        let offset = (self.vendor.mmap_offset(&*self.state.node, handle))
            .map_err(ObjectFileError::Offset)?;
        Ok(ObjectFile {
            file: self.file.file().clone(),
            offset,
            len: objects.size(object).map_err(unknown)?,
        })
    }

    fn file_mapping(&mut self, len: u64) -> Result<FileMapping, CallError> {
        if self.lost() {
            return Err(CallError::Lost);
        }
        let writable = file_mapping::writable(self.file.file(), len).map_err(CallError::Refused)?;
        Ok(FileMapping {
            file: self.file.file().clone(),
            writable,
        })
    }
}

fn memory_request(vm: SessionVm, changes: Vec<MemoryChange>) -> MemoryRequest {
    let runs = changes
        .iter()
        .filter_map(|change| match change {
            MemoryChange::Map { run, .. } => Some(run.clone()),
            MemoryChange::Unmap(_) => None,
        })
        .collect();
    MemoryRequest { vm, runs, changes }
}

impl<V: HostVendorDriver> LocalSession<V> {
    fn vm(&mut self, vm: SessionVm) -> Result<SessionVm, MemoryError> {
        if self.lost() {
            return Err(MemoryError::Lost);
        }
        if !self.state.vms.contains(vm) {
            return Err(MemoryError::UnknownVm(vm));
        }
        Ok(vm)
    }
}

/// # Safety
///
/// The region of the run must remain for as long as a VM maps a part of the range of the run.
unsafe fn memory_map(
    run: &MemoryRun,
    access: GpuAccess,
    page: NonZeroU64,
) -> Result<MemoryMap, RunFault> {
    run.check(access, page)?;
    let start = run.memory.as_ptr().addr() + run.offset;
    let read_only = !access.writable();
    let executable = access.executable();
    // SAFETY: a bind of the driver is the only way to map memory of this process into a VM. The
    // run lies within its mapping, which its region owns and which is readable and, for a bind
    // that the GPU may write, writable, and the caller vouches for the region.
    Ok(unsafe { MemoryMap::new(start, run.addr, run.len as u64, read_only, executable) })
}

struct ProcessMapping {
    memory: Arc<MmapRegion>,
    offset: usize,
}

impl Mapped for ProcessMapping {
    fn read(&self, offset: usize, out: &mut [u8]) -> Result<(), Errno> {
        self.memory
            .as_volatile_slice()
            .read_slice(out, self.offset + offset)
            .map_err(|_| Errno::EFAULT)
    }

    fn write(&self, offset: usize, bytes: &[u8]) -> Result<(), Errno> {
        self.memory
            .as_volatile_slice()
            .write_slice(bytes, self.offset + offset)
            .map_err(|_| Errno::EFAULT)
    }

    fn address(&self, offset: usize) -> u64 {
        (self.memory.as_ptr().addr() + self.offset + offset) as u64
    }
}

pub(super) struct BoundMemory {
    open: Box<OpenBinder>,
    binder: Option<Box<dyn MemoryBinder>>,
    vms: HashMap<SessionVm, BTreeMap<u64, BoundRun>>,
    unknown: HashMap<SessionVm, Vec<MemoryRun>>,
}

type OpenBinder = dyn Fn() -> Result<Box<dyn MemoryBinder>, MemoryBindError> + Send;

struct BoundRun {
    end: u64,
    memory: Arc<MmapRegion>,
}

impl BoundMemory {
    pub(super) fn new<V: HostVendorDriver>(vendor: V, node: Arc<dyn Node>) -> BoundMemory {
        BoundMemory {
            open: Box::new(move || vendor.memory_binder(&node)),
            binder: None,
            vms: HashMap::new(),
            unknown: HashMap::new(),
        }
    }

    fn binder(&mut self) -> Result<&mut dyn MemoryBinder, MemoryBindError> {
        match &mut self.binder {
            Some(binder) => Ok(&mut **binder),
            unopened @ None => Ok(&mut **unopened.insert((self.open)()?)),
        }
    }

    pub(super) fn bind(
        &mut self,
        vm: SessionVm,
        maps: &[MemoryMap],
    ) -> Result<(), MemoryBindError> {
        self.binder()?.bind(vm, maps)
    }

    pub(super) fn unbind(&mut self, vm: SessionVm, spans: &[Span<u64>]) -> Result<(), BindError> {
        let binder = self.binder().map_err(unbind_open_error)?;
        binder.unbind(vm, spans)
    }

    pub(super) fn record(&mut self, vm: SessionVm, runs: Vec<MemoryRun>) -> Vec<Arc<MmapRegion>> {
        let mut removed = Vec::new();
        let ranges = self.vms.entry(vm).or_default();
        for run in runs {
            let end = run.addr + run.len as u64;
            release(ranges, &(run.addr..end), &mut removed);
            let _new = ranges.insert(
                run.addr,
                BoundRun {
                    end,
                    memory: run.memory,
                },
            );
        }
        removed
    }

    pub(super) fn retain_unknown(&mut self, vm: SessionVm, runs: Vec<MemoryRun>) {
        self.unknown.entry(vm).or_default().extend(runs);
    }

    pub(super) fn apply(
        &mut self,
        vm: SessionVm,
        changes: Vec<MemoryChange>,
    ) -> (Vec<Arc<MmapRegion>>, Result<(), BindError>) {
        let mut removed = Vec::new();
        let mut first_error = None;
        for change in changes {
            match change {
                MemoryChange::Map { run, .. } => removed.extend(self.record(vm, vec![run])),
                MemoryChange::Unmap(range) => {
                    removed.extend(self.release(vm, &range));
                    if let Some(binder) = &mut self.binder
                        && let Err(error) = binder.on_unmapped(vm, slice::from_ref(&range))
                        && first_error.is_none()
                    {
                        first_error = Some(error);
                    }
                }
            }
        }
        (removed, first_error.map_or(Ok(()), Err))
    }

    pub(super) fn release(&mut self, vm: SessionVm, unmapped: &Span<u64>) -> Vec<Arc<MmapRegion>> {
        let mut removed = Vec::new();
        if let Some(ranges) = self.vms.get_mut(&vm) {
            release(ranges, unmapped, &mut removed);
        }
        removed
    }

    pub(super) fn release_vm(&mut self, vm: SessionVm) {
        let _gone = self.vms.remove(&vm);
        let _unknown = self.unknown.remove(&vm);
    }
}

fn release(
    ranges: &mut BTreeMap<u64, BoundRun>,
    unmapped: &Span<u64>,
    removed: &mut Vec<Arc<MmapRegion>>,
) {
    if let Some((_, before)) = ranges.range_mut(..unmapped.start).next_back()
        && before.end > unmapped.start
    {
        removed.push(before.memory.clone());
        let end = mem::replace(&mut before.end, unmapped.start);
        if end > unmapped.end {
            let memory = before.memory.clone();
            let _new = ranges.insert(unmapped.end, BoundRun { end, memory });
        }
    }
    let mut last = None;
    for (_, run) in ranges.extract_if(unmapped.clone(), |_, _| true) {
        if let Some(prev) = last.replace(run) {
            removed.push(prev.memory);
        }
    }
    if let Some(run) = last {
        if run.end > unmapped.end {
            removed.push(run.memory.clone());
            let _new = ranges.insert(unmapped.end, run);
        } else {
            removed.push(run.memory);
        }
    }
}

impl Drop for BoundMemory {
    fn drop(&mut self) {
        let mut unknown = mem::take(&mut self.unknown);
        let vms = mem::take(&mut self.vms).into_iter();
        for (vm, ranges) in vms {
            let runs = unknown.remove(&vm).unwrap_or_default();
            self.unbind_at_drop(vm, ranges, runs);
        }
        for (vm, runs) in unknown {
            self.unbind_at_drop(vm, BTreeMap::new(), runs);
        }
    }
}

impl BoundMemory {
    fn unbind_at_drop(
        &mut self,
        vm: SessionVm,
        ranges: BTreeMap<u64, BoundRun>,
        runs: Vec<MemoryRun>,
    ) {
        let mut spans: Vec<_> = (ranges.iter())
            .map(|(&start, run)| start..run.end)
            .collect();
        spans.extend(runs.iter().map(|run| run.addr..run.addr + run.len as u64));
        if spans.is_empty() {
            return;
        }
        if self.unbind(vm, &spans).is_err() {
            for run in ranges.into_values() {
                mem::forget(run.memory);
            }
            for run in runs {
                mem::forget(run.memory);
            }
        }
    }
}

fn unbind_open_error(error: MemoryBindError) -> BindError {
    match error {
        MemoryBindError::Bind(error) => error,
        MemoryBindError::NoCoherentMapping => BindError::Refused(Errno::EOPNOTSUPP),
        MemoryBindError::DeviceQuery(errno) => BindError::Refused(errno),
        MemoryBindError::UnknownDevice(_) => BindError::Refused(Errno::ENODEV),
        MemoryBindError::Unreachable => BindError::Refused(Errno::EFAULT),
    }
}

#[cfg(test)]
mod tests;
