// SPDX-License-Identifier: GPL-3.0-only

use std::ops::Range as Span;
use std::sync::{Arc, Mutex};

use ftlproxy_exec_objects::{Copier, Objects};
use ftlproxy_host_driver::copy::{CopyEngine, CopyFailure, ObjectHandle, Part};
use ftlproxy_mutex_lock::lock;
use ftlproxy_wire::session::ChangeList;

use crate::fake::FakeNode;

struct Recording {
    chunk_len: u64,
    written: Arc<Mutex<Vec<Span<u64>>>>,
}

impl CopyEngine for Recording {
    fn read(&mut self, _: &mut [Part<&mut [u8]>]) -> Result<(), CopyFailure> {
        Ok(())
    }

    fn write(&mut self, parts: &[Part<&[u8]>]) -> Result<(), CopyFailure> {
        let spans = parts.iter().map(|part| part.offset..part.end());
        lock(&self.written).extend(spans);
        Ok(())
    }

    fn takes(&self, _: &ObjectHandle) -> bool {
        true
    }

    fn chunk_len(&self) -> u64 {
        self.chunk_len
    }
}

#[test]
fn the_first_transfer_cuts_its_bytes_at_the_chunks_of_the_copy_engine() {
    let chunk_len = 3 * 4096;
    let written = Arc::default();
    let engine = Recording {
        chunk_len,
        written: Arc::clone(&written),
    };
    let copier = Copier::new(
        move || Ok(Some(Box::new(engine) as Box<dyn CopyEngine>)),
        None,
    );
    let mut objects = Objects::new(copier);
    let object = objects.insert(1, 8 * chunk_len, None, None).unwrap();
    let mut changes = ChangeList::<Vec<u8>>::new();
    changes.push(object, 1000, &vec![7; 5 * 4096]).unwrap();
    objects
        .write(&FakeNode::without_queries(), changes.shared())
        .unwrap();
    let written = lock(&written);
    assert_eq!(written.first().map(|part| part.start), Some(1000));
    assert_eq!(written.last().map(|part| part.end), Some(1000 + 5 * 4096));
    for part in written.iter() {
        assert_eq!(
            part.start / chunk_len,
            (part.end - 1) / chunk_len,
            "{part:?} crosses a multiple of the chunk"
        );
    }
}
