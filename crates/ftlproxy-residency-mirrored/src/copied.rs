// SPDX-License-Identifier: GPL-3.0-only

use std::fs::File;
use std::io;
use std::sync::{Arc, Mutex};

use ftlproxy_executor::{CallError, Session, errno};
use ftlproxy_mutex_lock::lock;
use ftlproxy_residency::written::{GuestBytes, Written};
use ftlproxy_residency::{Changed, ExecutorForm, Mappable, Resident, Source, Synced, WriteBack};
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::ObjectId;
use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, memfd_create};
use vm_memory::{FileOffset, GuestMemoryMmap, MmapRegion, VolatileMemory};

/// An object on the host whose bytes the CPU of the guest reaches through a copy in a memfd, made
/// once the guest maps the object. The residents of the object in every session that shares it
/// share the copy, so that the guest maps the same bytes in each, also after the session that made
/// the copy ended.
pub(crate) struct Copied {
    size: u64,
    copy: Arc<Mutex<Option<MemfdCopy>>>,
}

struct MemfdCopy {
    file: Arc<File>,
    memory: MmapRegion,
    written: Written,
}

impl Copied {
    pub(crate) fn new(size: u64) -> Copied {
        Copied {
            size,
            copy: Arc::default(),
        }
    }
}

impl Resident for Copied {
    fn size(&self) -> u64 {
        self.size
    }

    fn executor_form(&mut self) -> ExecutorForm<'_> {
        ExecutorForm::Synced(self)
    }

    fn mappable(&mut self) -> Option<&mut dyn Mappable> {
        Some(self)
    }

    fn share(&self) -> Result<Box<dyn Resident>, Errno> {
        Ok(Box::new(Copied {
            size: self.size,
            copy: self.copy.clone(),
        }))
    }
}

impl Synced for Copied {
    fn write_back(
        &mut self,
        _: &GuestMemoryMmap,
        id: ObjectId,
        write: &mut WriteBack,
    ) -> Result<(), CallError> {
        match &mut *lock(&self.copy) {
            Some(copy) => copy
                .written
                .write_changed(id, &mut Memfd(&copy.memory), write),
            None => Ok(()),
        }
    }

    fn written(&mut self, at: usize, bytes: &[u8]) {
        if let Some(copy) = &mut *lock(&self.copy) {
            copy.written.written(at, bytes);
        }
    }

    fn compared_len(&self) -> u64 {
        lock(&self.copy)
            .as_ref()
            .map_or(0, |copy| copy.written.bytes().len() as u64)
    }

    fn apply(&mut self, _: &GuestMemoryMmap, changed: Changed) -> Result<(), Errno> {
        match &mut *lock(&self.copy) {
            Some(copy) => copy.written.apply(changed, &mut Memfd(&copy.memory)),
            None => Ok(()),
        }
    }
}

impl Mappable for Copied {
    fn source(&mut self, session: &mut dyn Session, id: ObjectId) -> Result<Source, CallError> {
        let len = self.size;
        let mut copy = lock(&self.copy);
        let file = if let Some(made) = &*copy {
            made.file.clone()
        } else {
            let new = MemfdCopy::from_object(session, id, len)?;
            copy.insert(new).file.clone()
        };
        Ok(Source {
            file,
            offset: 0,
            len,
        })
    }
}

struct Memfd<'a>(&'a MmapRegion);

impl GuestBytes for Memfd<'_> {
    fn read(&mut self, at: usize, bytes: &mut [u8]) -> Result<(), Errno> {
        let slice = self
            .0
            .get_slice(at, bytes.len())
            .map_err(|_| Errno::EFAULT)?;
        let _all_bytes_of_the_slice = slice.copy_to(bytes);
        Ok(())
    }

    fn write(&mut self, at: usize, bytes: &[u8]) -> Result<(), Errno> {
        let slice = self
            .0
            .get_slice(at, bytes.len())
            .map_err(|_| Errno::EFAULT)?;
        slice.copy_from(bytes);
        Ok(())
    }
}

impl MemfdCopy {
    fn from_object(
        session: &mut dyn Session,
        object: ObjectId,
        size: u64,
    ) -> Result<MemfdCopy, CallError> {
        let failed = |error: io::Error| errno(&error);
        let flags = MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING;
        let file = memfd_create("ftlproxy-object", flags);
        let file = File::from(file.map_err(|error| failed(error.into()))?);
        file.set_len(size).map_err(failed)?;
        fcntl_add_seals(&file, SealFlags::SHRINK).map_err(|error| failed(error.into()))?;
        let len = usize::try_from(size).map_err(|_| Errno::ENOMEM)?;
        let offset = FileOffset::new(file.try_clone().map_err(failed)?, 0);
        let memory = MmapRegion::from_file(offset, len).map_err(|_| Errno::ENOMEM)?;
        let written = Written::read(session, object, size)?;
        let bytes = memory.get_slice(0, len).map_err(|_| Errno::EFAULT)?;
        bytes.copy_from(written.bytes());
        Ok(MemfdCopy {
            file: Arc::new(file),
            memory,
            written,
        })
    }
}
