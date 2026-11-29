// SPDX-License-Identifier: GPL-3.0-only

use std::collections::HashMap;
use std::fs::Metadata;
use std::os::unix::fs::MetadataExt;
use std::ptr;
use std::sync::Arc;

use vm_memory::{GuestMemoryBackend, GuestMemoryMmap, GuestMemoryRegion, GuestRegionMmap};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct SourceId {
    device: u64,
    inode: u64,
    offset: u64,
}

impl SourceId {
    pub(crate) fn of(metadata: &Metadata, offset: u64) -> SourceId {
        SourceId {
            device: metadata.dev(),
            inode: metadata.ino(),
            offset,
        }
    }
}

#[derive(Default)]
pub(crate) struct Table {
    memory: Option<Arc<GuestMemoryMmap>>,
    sources: HashMap<usize, SourceId>,
}

impl Table {
    pub(crate) fn next(&self, memory: Arc<GuestMemoryMmap>) -> Table {
        let sources = memory
            .iter()
            .filter_map(|range| {
                let address = ptr::from_ref(range).addr();
                let source = self.sources.get(&address).copied();
                Some((address, source.or_else(|| source_of(range))?))
            })
            .collect();
        Table {
            memory: Some(memory),
            sources,
        }
    }

    pub(crate) fn contains(&self, source: SourceId) -> bool {
        self.sources.values().any(|known| *known == source)
    }

    pub(crate) fn ranges(&self) -> usize {
        self.memory
            .as_ref()
            .map_or(0, |memory| memory.num_regions())
    }
}

pub(crate) fn source_of(range: &GuestRegionMmap) -> Option<SourceId> {
    let file = range.file_offset()?;
    let metadata = file.file().metadata().ok()?;
    Some(SourceId::of(&metadata, file.start()))
}
