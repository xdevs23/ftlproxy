// SPDX-License-Identifier: GPL-3.0-only

use std::mem;
use std::ops::Range as Span;
use std::sync::Arc;

use ftlproxy_host_driver::copy::{ObjectHandle, Part};
use ftlproxy_host_driver::{Mapped, Node};
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{
    CHANGE_BLOCK, Change, ChangeList, Changes, JoinedChanges, ObjectId, Range, RangeList, SessionVm,
};
use ftlproxy_wire::span::cut_at_multiples;

use super::copier::{Copier, Off};
use super::table::Table;

const BLOCK: usize = CHANGE_BLOCK;

const SHADOW_CHUNK: usize = 4096;
const _: () = assert!(SHADOW_CHUNK.is_multiple_of(BLOCK));

#[derive(Default)]
pub struct Objects {
    table: Table<Object>,
    copier: Copier,
}

struct Object {
    handle: u32,
    size: u64,
    vm: Option<SessionVm>,
    export_refused: Option<Errno>,
    mapping: Option<Arc<dyn Mapped>>,
    shadow: Shadow,
}

#[derive(Default)]
struct Shadow(Vec<Option<Box<[u8]>>>);

#[derive(Clone, Copy)]
struct Piece {
    item: usize,
    object: ObjectId,
    offset: u64,
    len: usize,
    skip: usize,
}

impl Objects {
    #[must_use]
    pub fn new(copier: Copier) -> Objects {
        Objects {
            table: Table::default(),
            copier,
        }
    }

    /// Adds an object that the session created, private to the VM `vm` if any, which the driver
    /// refuses to export with `export_refused` if it refuses.
    ///
    /// # Errors
    ///
    /// Fails with `ENOMEM` once every id is given.
    pub fn insert(
        &mut self,
        handle: u32,
        size: u64,
        vm: Option<SessionVm>,
        export_refused: Option<Errno>,
    ) -> Result<ObjectId, Errno> {
        let id = self.table.insert(Object {
            handle,
            size,
            vm,
            export_refused,
            mapping: None,
            shadow: Shadow::default(),
        })?;
        Ok(ObjectId(id))
    }

    /// Adds an object that the session imported from an export, with the mapping of its bytes if
    /// the export has one.
    ///
    /// # Errors
    ///
    /// Fails with `ENOMEM` once every id is given.
    pub fn insert_imported(
        &mut self,
        handle: u32,
        size: u64,
        mapping: Option<Arc<dyn Mapped>>,
    ) -> Result<ObjectId, Errno> {
        let id = self.table.insert(Object {
            handle,
            size,
            vm: None,
            export_refused: None,
            mapping,
            shadow: Shadow::default(),
        })?;
        Ok(ObjectId(id))
    }

    /// Whether an object of the session has the handle `handle`.
    #[must_use]
    pub fn has_handle(&self, handle: u32) -> bool {
        self.table.values().any(|object| object.handle == handle)
    }

    /// The handle of an object that the driver may export.
    ///
    /// # Errors
    ///
    /// Fails with `ENOENT` for an object that the session lacks, and with the error number of the
    /// driver for an object that it refuses to export.
    pub fn exportable_handle(&self, id: ObjectId) -> Result<u32, Errno> {
        let object = self.table.get(id.get())?;
        match object.export_refused {
            Some(refused) => Err(refused),
            None => Ok(object.handle),
        }
    }

    /// # Errors
    ///
    /// Fails with `ENOENT` for an object that the session lacks.
    pub fn handle(&self, id: ObjectId) -> Result<u32, Errno> {
        Ok(self.table.get(id.get())?.handle)
    }

    /// # Errors
    ///
    /// Fails with `ENOENT` for an object that the session lacks.
    pub fn size(&self, id: ObjectId) -> Result<u64, Errno> {
        Ok(self.table.get(id.get())?.size)
    }

    /// The VM that the object is private to, if any.
    ///
    /// # Errors
    ///
    /// Fails with `ENOENT` for an object that the session lacks.
    pub fn vm(&self, id: ObjectId) -> Result<Option<SessionVm>, Errno> {
        Ok(self.table.get(id.get())?.vm)
    }

    pub fn remove(&mut self, id: ObjectId) {
        let _closed = self.table.remove(id.get());
    }

    /// # Errors
    ///
    /// Fails with `ENOENT` for an object that the session lacks, and with the error of `node` when
    /// it cannot map the object.
    pub fn mapping(
        &mut self,
        node: &dyn Node,
        id: ObjectId,
    ) -> Result<(Arc<dyn Mapped>, u64), Errno> {
        let object = self.table.get_mut(id.get())?;
        let mapping = match &object.mapping {
            Some(mapping) => mapping.clone(),
            None => object
                .mapping
                .insert(node.map(object.handle, object.size)?)
                .clone(),
        };
        Ok((mapping, object.size))
    }

    /// # Errors
    ///
    /// A range outside its object fails with `EINVAL`, and one of an object that the session lacks
    /// with `ENOENT`.
    pub fn read(&mut self, node: &dyn Node, range: Range) -> Result<Vec<u8>, Errno> {
        let _within = self.check(range)?;
        let mut bytes = Vec::new();
        let item = (range.object, range.offset, range.len as usize);
        let batch_len = self.copier.chunk_len();
        for_each_batch(batch_len, [item].into_iter(), |pieces| {
            let start = bytes.len();
            let len = pieces.iter().map(|piece| piece.len).sum::<usize>();
            bytes.try_reserve_exact(len).map_err(|_| Errno::ENOMEM)?;
            bytes.resize(start + len, 0);
            self.fetch(node, pieces, &mut bytes[start..])
        })?;
        Ok(bytes)
    }

    /// # Errors
    ///
    /// A change outside its object, or one that overlaps another change, fails with `EINVAL` before
    /// any byte is written, and one of an object that the session lacks with `ENOENT`.
    pub fn write(&mut self, node: &dyn Node, changes: ChangeList<&[u8]>) -> Result<(), Errno> {
        let mut spans = Vec::new();
        let mut list = Vec::new();
        for change in changes.iter() {
            let size = self.table.get(change.object.get())?.size;
            let start = checked_offset(size, change.offset, change.bytes.len())?;
            spans.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
            spans.push((change.object, start..start + change.bytes.len()));
            list.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
            list.push(change);
        }
        disjoint(&mut spans)?;
        let items = list
            .iter()
            .map(|change| (change.object, change.offset, change.bytes.len()));
        let batch_len = self.copier.chunk_len();
        for_each_batch(batch_len, items, |pieces| self.store(node, pieces, &list))?;
        for change in list {
            let offset = usize::try_from(change.offset).map_err(|_| Errno::EINVAL)?;
            let shadow = &mut self.table.get_mut(change.object.get())?.shadow;
            shadow.remember(offset, change.bytes)?;
        }
        Ok(())
    }

    /// # Errors
    ///
    /// A range outside its object, or one that overlaps another range, fails with `EINVAL` before
    /// any byte is read, and one of an object that the session lacks with `ENOENT`.
    pub fn read_changed(
        &mut self,
        node: &dyn Node,
        ranges: RangeList<&[u8]>,
    ) -> Result<Vec<u8>, Errno> {
        let mut spans = Vec::new();
        let mut list = Vec::new();
        for range in ranges.iter() {
            let start = self.check(range)?;
            spans.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
            spans.push((range.object, start..start + range.len as usize));
            list.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
            list.push(range);
        }
        disjoint(&mut spans)?;
        let mut changes = JoinedChanges::default();
        let mut now = Vec::new();
        let items = list
            .iter()
            .map(|range| (range.object, range.offset, range.len as usize));
        let batch_len = self.copier.chunk_len();
        for_each_batch(batch_len, items, |pieces| {
            let len = pieces.iter().map(|piece| piece.len).sum::<usize>();
            now.clear();
            now.try_reserve_exact(len).map_err(|_| Errno::ENOMEM)?;
            now.resize(len, 0);
            self.fetch(node, pieces, &mut now)?;
            let mut at = 0;
            for piece in pieces {
                if piece.skip == 0 {
                    changes.close_last();
                }
                self.push_changed(piece, &now[at..at + piece.len], &mut changes)?;
                at += piece.len;
            }
            Ok(())
        })?;
        let changes = changes.into_list();
        for change in Changes::new(&changes) {
            let change = change.map_err(|_| Errno::EIO)?;
            let offset = usize::try_from(change.offset).map_err(|_| Errno::EIO)?;
            let shadow = &mut self.table.get_mut(change.object.get())?.shadow;
            shadow.remember(offset, change.bytes)?;
        }
        Ok(changes)
    }

    fn check(&self, range: Range) -> Result<usize, Errno> {
        let size = self.table.get(range.object.get())?.size;
        checked_offset(size, range.offset, range.len as usize)
    }

    fn fetch(&mut self, node: &dyn Node, pieces: &[Piece], out: &mut [u8]) -> Result<(), Errno> {
        let mut parts = Vec::new();
        parts
            .try_reserve_exact(pieces.len())
            .map_err(|_| Errno::ENOMEM)?;
        let mut rest = out;
        for piece in pieces {
            let (bytes, tail) = mem::take(&mut rest).split_at_mut(piece.len);
            rest = tail;
            parts.push(self.part(piece, bytes)?);
        }
        let engine = |copier: &mut Copier, taken: &mut [(ObjectId, Part<&mut [u8]>)]| {
            copier.read(&mut engine_parts(taken, |bytes| &mut **bytes))
        };
        self.route(node, parts, engine, |mapping, offset, part| {
            mapping.read(offset, part.bytes)
        })
    }

    fn store(
        &mut self,
        node: &dyn Node,
        pieces: &[Piece],
        changes: &[Change<'_>],
    ) -> Result<(), Errno> {
        let mut parts = Vec::new();
        parts
            .try_reserve_exact(pieces.len())
            .map_err(|_| Errno::ENOMEM)?;
        for piece in pieces {
            let bytes = &changes[piece.item].bytes[piece.skip..piece.skip + piece.len];
            parts.push(self.part(piece, bytes)?);
        }
        let engine = |copier: &mut Copier, taken: &mut [(ObjectId, Part<&[u8]>)]| {
            copier.write(&engine_parts(taken, |bytes| &**bytes))
        };
        self.route(node, parts, engine, |mapping, offset, part| {
            mapping.write(offset, part.bytes)
        })
    }

    fn part<B>(&self, piece: &Piece, bytes: B) -> Result<(ObjectId, Part<B>), Errno> {
        let object = self.table.get(piece.object.get())?;
        let part = Part {
            object: ObjectHandle {
                handle: object.handle,
                size: object.size,
                vm: object.vm,
            },
            offset: piece.offset,
            bytes,
        };
        Ok((piece.object, part))
    }

    fn route<B>(
        &mut self,
        node: &dyn Node,
        parts: Vec<(ObjectId, Part<B>)>,
        engine: impl FnOnce(&mut Copier, &mut [(ObjectId, Part<B>)]) -> Result<(), Off>,
        mut cpu: impl FnMut(&dyn Mapped, usize, Part<B>) -> Result<(), Errno>,
    ) -> Result<(), Errno> {
        let (mut taken, mut rest) = (Vec::new(), Vec::new());
        taken
            .try_reserve_exact(parts.len())
            .map_err(|_| Errno::ENOMEM)?;
        rest.try_reserve_exact(parts.len())
            .map_err(|_| Errno::ENOMEM)?;
        for (id, part) in parts {
            if self.copier.takes(&part.object) {
                taken.push((id, part));
            } else {
                rest.push((id, part));
            }
        }
        if !taken.is_empty()
            && let Err(_off) = engine(&mut self.copier, &mut taken)
        {
            rest.append(&mut taken);
        }
        for (id, part) in rest {
            let (mapping, _) = self.mapping(node, id)?;
            let offset = usize::try_from(part.offset).map_err(|_| Errno::EINVAL)?;
            cpu(&*mapping, offset, part)?;
        }
        Ok(())
    }

    fn push_changed(
        &self,
        piece: &Piece,
        now: &[u8],
        changes: &mut JoinedChanges,
    ) -> Result<(), Errno> {
        let start = usize::try_from(piece.offset).map_err(|_| Errno::EINVAL)?;
        let shadow = &self.table.get(piece.object.get())?.shadow;
        for run in shadow.differing(start, now)? {
            let bytes = &now[run.start - start..run.end - start];
            let len = u32::try_from(bytes.len()).map_err(|_| Errno::EINVAL)?;
            changes
                .push(piece.object, run.start as u64, len)
                .map_err(|_| Errno::ENOMEM)?
                .copy_from_slice(bytes);
        }
        Ok(())
    }
}

fn engine_parts<'t, B, V>(
    taken: &'t mut [(ObjectId, Part<B>)],
    borrow: impl Fn(&'t mut B) -> V,
) -> Vec<Part<V>> {
    taken
        .iter_mut()
        .map(|(_, part)| Part {
            object: part.object,
            offset: part.offset,
            bytes: borrow(&mut part.bytes),
        })
        .collect()
}

fn for_each_batch(
    batch_len: u64,
    items: impl Iterator<Item = (ObjectId, u64, usize)>,
    mut run: impl FnMut(&[Piece]) -> Result<(), Errno>,
) -> Result<(), Errno> {
    let (mut batch, mut filled) = (Vec::new(), 0);
    for (item, (object, offset, len)) in items.enumerate() {
        for span in cut_at_multiples(offset..offset + len as u64, batch_len) {
            let len = span.end - span.start;
            if filled + len > batch_len {
                run(&batch)?;
                batch.clear();
                filled = 0;
            }
            batch.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
            batch.push(Piece {
                item,
                object,
                offset: span.start,
                len: usize::try_from(len).map_err(|_| Errno::ENOMEM)?,
                skip: usize::try_from(span.start - offset).map_err(|_| Errno::ENOMEM)?,
            });
            filled += len;
        }
    }
    if !batch.is_empty() {
        run(&batch)?;
    }
    Ok(())
}

impl Shadow {
    fn differing(&self, start: usize, now: &[u8]) -> Result<Vec<Span<usize>>, Errno> {
        let mut runs: Vec<Span<usize>> = Vec::new();
        for chunk in cut_at_multiples(start..start + now.len(), SHADOW_CHUNK) {
            if now[chunk.start - start..chunk.end - start] == *self.shadow_bytes(chunk.clone()) {
                continue;
            }
            for block in cut_at_multiples(chunk, BLOCK) {
                if now[block.start - start..block.end - start] == *self.shadow_bytes(block.clone())
                {
                    continue;
                }
                match runs.last_mut() {
                    Some(run) if run.end == block.start => run.end = block.end,
                    _ => {
                        runs.try_reserve(1).map_err(|_| Errno::ENOMEM)?;
                        runs.push(block);
                    }
                }
            }
        }
        Ok(runs)
    }

    fn shadow_bytes(&self, span: Span<usize>) -> &[u8] {
        const ZEROS: [u8; SHADOW_CHUNK] = [0; SHADOW_CHUNK];
        let chunk = self
            .0
            .get(span.start / SHADOW_CHUNK)
            .and_then(Option::as_deref);
        &chunk.unwrap_or(&ZEROS)[span.start % SHADOW_CHUNK..][..span.len()]
    }

    fn remember(&mut self, offset: usize, bytes: &[u8]) -> Result<(), Errno> {
        let zeros = |bytes: &[u8]| bytes.iter().all(|byte| *byte == 0);
        for span in cut_at_multiples(offset..offset + bytes.len(), SHADOW_CHUNK) {
            let new = &bytes[span.start - offset..span.end - offset];
            let index = span.start / SHADOW_CHUNK;
            if self.0.get(index).is_none_or(Option::is_none) {
                if zeros(new) {
                    continue;
                }
                if index >= self.0.len() {
                    let more = index + 1 - self.0.len();
                    self.0.try_reserve(more).map_err(|_| Errno::ENOMEM)?;
                    self.0.resize_with(index + 1, || None);
                }
                self.0[index] = Some(zeroed_chunk()?);
            }
            let slot = &mut self.0[index];
            if let Some(chunk) = slot {
                chunk[span.start % SHADOW_CHUNK..][..span.len()].copy_from_slice(new);
                if zeros(new) && zeros(chunk) {
                    *slot = None;
                }
            }
        }
        Ok(())
    }
}

fn zeroed_chunk() -> Result<Box<[u8]>, Errno> {
    let mut chunk = Vec::new();
    chunk
        .try_reserve_exact(SHADOW_CHUNK)
        .map_err(|_| Errno::ENOMEM)?;
    chunk.resize(SHADOW_CHUNK, 0);
    Ok(chunk.into_boxed_slice())
}

fn disjoint(spans: &mut [(ObjectId, Span<usize>)]) -> Result<(), Errno> {
    spans.sort_unstable_by_key(|(object, span)| (*object, span.start));
    let overlap = spans
        .windows(2)
        .any(|pair| pair[0].0 == pair[1].0 && pair[0].1.end > pair[1].1.start);
    if overlap {
        return Err(Errno::EINVAL);
    }
    Ok(())
}

fn checked_offset(size: u64, offset: u64, len: usize) -> Result<usize, Errno> {
    fits(size, offset, len)?;
    usize::try_from(offset).map_err(|_| Errno::EINVAL)
}

fn fits(size: u64, offset: u64, len: usize) -> Result<(), Errno> {
    let end = offset.checked_add(len as u64).ok_or(Errno::EINVAL)?;
    if end > size {
        return Err(Errno::EINVAL);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
