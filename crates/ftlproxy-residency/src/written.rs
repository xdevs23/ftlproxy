// SPDX-License-Identifier: GPL-3.0-only

use std::{mem, ops};

use ftlproxy_executor::{CallError, Session, TRANSFER_LEN};
use ftlproxy_wire::Errno;
use ftlproxy_wire::session::{CHANGE_BLOCK, ChangeList, Changes, ObjectId, Range, RangeList};

const SCAN_LEN: usize = 1 << 20;

const COMPARED: usize = 64;

pub trait GuestBytes {
    /// # Errors
    ///
    /// Fails with the error number of guest RAM that cannot be read.
    fn read(&mut self, at: usize, bytes: &mut [u8]) -> Result<(), Errno>;

    /// # Errors
    ///
    /// Fails with the error number of guest RAM that cannot be written.
    fn write(&mut self, at: usize, bytes: &[u8]) -> Result<(), Errno>;
}

pub struct Written(Vec<u8>);

pub struct Changed(Vec<(usize, Vec<u8>)>);

pub struct WriteBack<'s> {
    session: &'s mut dyn Session,
    limit: usize,
    list: ChangeList<Vec<u8>>,
    written: Vec<ChangeList<Vec<u8>>>,
}

impl<'s> WriteBack<'s> {
    #[must_use]
    pub fn new(session: &'s mut dyn Session, limit: usize) -> WriteBack<'s> {
        WriteBack {
            session,
            limit,
            list: ChangeList::new(),
            written: Vec::new(),
        }
    }

    fn put(
        &mut self,
        object_written: &mut Written,
        object: ObjectId,
        mut at: usize,
        mut bytes: &[u8],
    ) -> Result<(), CallError> {
        while !bytes.is_empty() {
            let len = bytes.len().min(self.list.room(self.limit));
            if len == 0 {
                let sent = self.send()?;
                if sent.iter().all(|change| change.object == object) {
                    for change in sent.iter() {
                        object_written.written(offset(change.offset)?, change.bytes);
                    }
                } else {
                    self.written.push(sent);
                }
                continue;
            }
            let pushed = self.list.push(object, at as u64, &bytes[..len]);
            pushed.map_err(|_| Errno::ENOMEM)?;
            (at, bytes) = (at + len, &bytes[len..]);
        }
        Ok(())
    }

    /// # Errors
    ///
    /// Fails with the error of the write.
    pub fn finish(&mut self) -> Result<(), CallError> {
        if !self.list.is_empty() {
            let sent = self.send()?;
            self.written.push(sent);
        }
        Ok(())
    }

    /// # Errors
    ///
    /// Fails with `EIO` for a change whose offset the backend cannot address.
    pub fn take_written(
        &mut self,
        mut written: impl FnMut(ObjectId, usize, &[u8]),
    ) -> Result<(), CallError> {
        for list in mem::take(&mut self.written) {
            for change in list.iter() {
                written(change.object, offset(change.offset)?, change.bytes);
            }
        }
        Ok(())
    }

    fn send(&mut self) -> Result<ChangeList<Vec<u8>>, CallError> {
        let list = mem::take(&mut self.list);
        self.session.write(list.shared())?;
        Ok(list)
    }
}

fn offset(offset: u64) -> Result<usize, Errno> {
    usize::try_from(offset).map_err(|_| Errno::EIO)
}

impl Written {
    /// # Errors
    ///
    /// Fails with `ENOMEM` for a copy that the backend has no memory for.
    pub fn zeroed(size: u64) -> Result<Written, Errno> {
        let len = usize::try_from(size).map_err(|_| Errno::ENOMEM)?;
        let mut written = Vec::new();
        written.try_reserve_exact(len).map_err(|_| Errno::ENOMEM)?;
        written.resize(len, 0);
        Ok(Written(written))
    }

    /// # Errors
    ///
    /// Fails with the error number of the read, or `ENOMEM`.
    pub fn read(
        session: &mut dyn Session,
        object: ObjectId,
        size: u64,
    ) -> Result<Written, CallError> {
        let mut written = Written::zeroed(size)?;
        for (index, chunk) in written.0.chunks_mut(TRANSFER_LEN).enumerate() {
            let range = Range {
                object,
                offset: (index * TRANSFER_LEN) as u64,
                len: u32::try_from(chunk.len()).map_err(|_| Errno::EIO)?,
            };
            let bytes = session.read(range)?;
            if bytes.len() != chunk.len() {
                return Err(Errno::EIO.into());
            }
            chunk.copy_from_slice(&bytes);
        }
        Ok(written)
    }

    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }

    /// # Errors
    ///
    /// Fails with the error number of a read or write.
    pub fn write_changed(
        &mut self,
        object: ObjectId,
        guest: &mut dyn GuestBytes,
        write: &mut WriteBack,
    ) -> Result<(), CallError> {
        let len = self.0.len();
        let mut now = vec![0; len.min(SCAN_LEN)];
        for start in (0..len).step_by(SCAN_LEN) {
            let end = len.min(start + SCAN_LEN);
            let now = &mut now[..end - start];
            guest.read(start, now)?;
            for run in differing(now, &self.0[start..end]) {
                write.put(self, object, start + run.start, &now[run])?;
            }
        }
        Ok(())
    }

    pub fn written(&mut self, at: usize, bytes: &[u8]) {
        self.0[at..at + bytes.len()].copy_from_slice(bytes);
    }

    /// # Errors
    ///
    /// Fails with the error of a read or write of `guest`.
    pub fn apply(&mut self, changed: Changed, guest: &mut dyn GuestBytes) -> Result<(), Errno> {
        for (at, new) in changed.0 {
            let last = &mut self.0[at..at + new.len()];
            let mut now = vec![0; new.len()];
            guest.read(at, &mut now)?;
            for run in taken(&now, last, &new) {
                guest.write(at + run.start, &new[run])?;
            }
            last.copy_from_slice(&new);
        }
        Ok(())
    }
}

/// # Errors
///
/// Fails with the error of a read, and with `EIO` for a change that lies in none of the ranges.
pub fn read_changed(
    session: &mut dyn Session,
    objects: &[(ObjectId, u64)],
    limit: usize,
) -> Result<Vec<(ObjectId, Changed)>, CallError> {
    let mut read: Vec<(ObjectId, Changed)> = Vec::new();
    for ranges in requests(objects, limit)? {
        let list = session.read_changed(ranges.shared())?;
        let mut ranges = ranges.iter();
        let mut range = ranges.next();
        for change in Changes::new(&list) {
            let change = change.map_err(|_| Errno::EIO)?;
            let end = change.offset.checked_add(change.bytes.len() as u64);
            let end = end.ok_or(Errno::EIO)?;
            let inside = |range: &Range| {
                range.object == change.object
                    && range.offset <= change.offset
                    && end <= range.offset + u64::from(range.len)
            };
            while range.is_some_and(|range| !inside(&range)) {
                range = ranges.next();
            }
            if range.is_none() {
                return Err(Errno::EIO.into());
            }
            let at = usize::try_from(change.offset).map_err(|_| Errno::EIO)?;
            let new = (at, change.bytes.to_vec());
            match read.last_mut() {
                Some((object, changed)) if *object == change.object => changed.0.push(new),
                _ => read.push((change.object, Changed(vec![new]))),
            }
        }
    }
    Ok(read)
}

fn requests(objects: &[(ObjectId, u64)], limit: usize) -> Result<Vec<RangeList<Vec<u8>>>, Errno> {
    let piece = limit / 2 - limit / 2 % CHANGE_BLOCK;
    let mut requests = Vec::new();
    let (mut list, mut bound) = (RangeList::<Vec<u8>>::new(), 0);
    for &(object, len) in objects {
        for offset in (0..len).step_by(piece) {
            let len = u32::try_from((len - offset).min(piece as u64)).map_err(|_| Errno::EIO)?;
            let range = Range {
                object,
                offset,
                len,
            };
            if !list.is_empty() && bound + range.changes_bound() > limit as u64 {
                requests.push(mem::take(&mut list));
                bound = 0;
            }
            list.push(range).map_err(|_| Errno::ENOMEM)?;
            bound += range.changes_bound();
        }
    }
    if !list.is_empty() {
        requests.push(list);
    }
    Ok(requests)
}

fn taken(guest: &[u8], last: &[u8], new: &[u8]) -> Vec<ops::Range<usize>> {
    runs((0..last.len()).filter(|&index| guest[index] == last[index] && new[index] != last[index]))
}

fn differing(now: &[u8], last: &[u8]) -> Vec<ops::Range<usize>> {
    let pieces = now.chunks(COMPARED).zip(last.chunks(COMPARED));
    let indexes = (0..)
        .step_by(COMPARED)
        .zip(pieces)
        .filter(|(_, (now, last))| now != last)
        .flat_map(|(start, (now, last))| {
            let differ = now.iter().zip(last.iter()).enumerate();
            let differ = differ.filter(|(_, (now, last))| now != last);
            differ.map(move |(index, _)| start + index)
        });
    runs(indexes)
}

fn runs(indexes: impl Iterator<Item = usize>) -> Vec<ops::Range<usize>> {
    let mut runs: Vec<ops::Range<usize>> = Vec::new();
    for index in indexes {
        match runs.last_mut() {
            Some(run) if run.end == index => run.end += 1,
            _ => runs.push(index..index + 1),
        }
    }
    runs
}

#[cfg(test)]
mod tests {
    use ftlproxy_executor::{CallError, Session};
    use ftlproxy_wire::session::{
        CHANGE_BLOCK, ChangeList, ObjectId, SessionReply, SessionRequest, push_change,
    };
    use ftlproxy_wire::{Errno, SessionId};

    use super::{
        COMPARED, GuestBytes, SCAN_LEN, TRANSFER_LEN, WriteBack, Written, differing, read_changed,
        requests, runs, taken,
    };

    const GPU: u8 = 0xee;

    const LIMIT: usize = SCAN_LEN;

    struct Host {
        objects: Vec<Vec<u8>>,
        writes: Vec<Vec<(u32, u64, usize)>>,
        reads_of_changes: usize,
        stray: bool,
    }

    impl Host {
        fn new(lens: &[usize]) -> Host {
            Host {
                objects: lens.iter().map(|&len| vec![GPU; len]).collect(),
                writes: Vec::new(),
                reads_of_changes: 0,
                stray: false,
            }
        }

        fn assert_written(&self, id: u32, guest: &[u8]) {
            let bytes = &self.objects[id as usize - 1];
            for (index, (host, guest)) in bytes.iter().zip(guest).enumerate() {
                let expected = if *guest == 0 { GPU } else { *guest };
                assert_eq!(*host, expected, "byte {index} of object {id}");
            }
        }
    }

    impl Session for Host {
        fn id(&self) -> SessionId {
            SessionId(1)
        }

        fn run(
            &mut self,
            request: SessionRequest<&[u8]>,
        ) -> Result<SessionReply<Vec<u8>>, CallError> {
            match request {
                SessionRequest::Write(changes) => {
                    assert!(changes.len() <= LIMIT, "a write within the limit");
                    let mut write = Vec::new();
                    for change in changes.iter() {
                        let id = change.object.get();
                        let at = usize::try_from(change.offset).unwrap();
                        let len = change.bytes.len();
                        let bytes = &mut self.objects[id as usize - 1];
                        bytes[at..at + len].copy_from_slice(change.bytes);
                        write.push((id, change.offset, len));
                    }
                    self.writes.push(write);
                    Ok(SessionReply::Done)
                }
                SessionRequest::ReadChanged(ranges) => {
                    self.reads_of_changes += 1;
                    let (mut list, mut bound) = (Vec::new(), 0);
                    let block = CHANGE_BLOCK as u64;
                    for range in ranges.iter() {
                        bound += range.changes_bound();
                        let end = range.offset + u64::from(range.len);
                        let first = range.offset / block;
                        for index in (first..end.div_ceil(block)).filter(|index| index % 2 == 0) {
                            let start = range.offset.max(index * block);
                            let len = end.min((index + 1) * block) - start;
                            let len = u32::try_from(len).unwrap();
                            push_change(&mut list, range.object, start, len)
                                .unwrap()
                                .fill(7);
                        }
                    }
                    assert!(list.len() as u64 <= bound, "the changes within their bound");
                    if self.stray {
                        push_change(&mut list, object(99), 0, 1).unwrap().fill(7);
                    }
                    Ok(SessionReply::Changes(list))
                }
                _ => unreachable!("a write-back writes, and a read-back reads changes"),
            }
        }

        fn drain_binds(&mut self) -> Result<(), CallError> {
            Ok(())
        }
    }

    impl GuestBytes for Vec<u8> {
        fn read(&mut self, at: usize, bytes: &mut [u8]) -> Result<(), Errno> {
            bytes.copy_from_slice(&self[at..at + bytes.len()]);
            Ok(())
        }

        fn write(&mut self, at: usize, bytes: &[u8]) -> Result<(), Errno> {
            self[at..at + bytes.len()].copy_from_slice(bytes);
            Ok(())
        }
    }

    fn object(id: u32) -> ObjectId {
        ObjectId::new(id).unwrap()
    }

    fn write_back(written: &mut Written, host: &mut Host, guest: &mut Vec<u8>) {
        let mut write = WriteBack::new(host, LIMIT);
        written.write_changed(object(1), guest, &mut write).unwrap();
        write.finish().unwrap();
        let taken = write.take_written(|_, at, bytes| written.written(at, bytes));
        taken.unwrap();
    }

    fn encoded(len: usize) -> usize {
        let mut list = ChangeList::<Vec<u8>>::new();
        list.push(object(1), 0, &vec![1; len]).unwrap();
        list.len()
    }

    #[test]
    fn a_write_covers_the_changed_bytes_alone_in_lists_within_the_limit() {
        let sl = SCAN_LEN as u64;
        let len = 3 * SCAN_LEN;
        let mut written = Written::zeroed(len as u64).unwrap();
        let mut guest = vec![0; len];
        guest[10] = 1;
        guest[12] = 1;
        guest[SCAN_LEN - 2..SCAN_LEN + 2].fill(1);
        guest[2 * SCAN_LEN..].fill(1);
        let mut host = Host::new(&[len]);
        write_back(&mut written, &mut host, &mut guest);
        let before = 2 * encoded(1) + 2 * encoded(2);
        let first = LIMIT - before - encoded(0);
        let writes = [
            vec![
                (1, 10, 1),
                (1, 12, 1),
                (1, sl - 2, 2),
                (1, sl, 2),
                (1, 2 * sl, first),
            ],
            vec![(1, 2 * sl + first as u64, LIMIT - first)],
        ];
        assert_eq!(host.writes, writes);
        host.assert_written(1, &guest);

        guest[2 * SCAN_LEN - 1] = 2;
        host.writes.clear();
        write_back(&mut written, &mut host, &mut guest);
        assert_eq!(host.writes, [[(1, 2 * sl - 1, 1)]], "the rest was written");
        host.assert_written(1, &guest);
    }

    #[test]
    fn a_write_back_takes_as_few_writes_as_its_changes_fit_in() {
        let len = 4 << 20;
        let mut alternating = vec![0; len];
        alternating.iter_mut().step_by(2).for_each(|byte| *byte = 1);
        let mut host = Host::new(&[len]);
        let mut written = Written::zeroed(len as u64).unwrap();
        write_back(&mut written, &mut host, &mut alternating);
        host.assert_written(1, &alternating);
        let per_write = LIMIT / encoded(1);
        assert_eq!(host.writes.len(), (len / 2).div_ceil(per_write));

        let run = 4096 - encoded(0);
        let mut separated: Vec<u8> = (0..len)
            .map(|index| u8::from(index % (run + 1) != run))
            .collect();
        let mut host = Host::new(&[len]);
        let mut written = Written::zeroed(len as u64).unwrap();
        write_back(&mut written, &mut host, &mut separated);
        host.assert_written(1, &separated);
        let changed = runs((0..len).filter(|&index| separated[index] != 0));
        let total: usize = changed.iter().map(|run| encoded(run.len())).sum();
        assert_eq!(host.writes.len(), total.div_ceil(LIMIT));
    }

    #[test]
    fn a_write_back_of_several_objects_shares_its_writes_and_sets_each_as_written() {
        let len = 8192;
        let one = encoded(1);
        for (limit, writes) in [
            (LIMIT, vec![vec![(1, 10, 1), (2, 20, 2)]]),
            (
                2 * one,
                vec![vec![(1, 10, 1), (2, 20, 1)], vec![(2, 21, 1)]],
            ),
        ] {
            let mut host = Host::new(&[len, len]);
            let mut written = [(); 2].map(|()| Written::zeroed(len as u64).unwrap());
            let mut guests = [vec![0; len], vec![0; len]];
            guests[0][10] = 1;
            guests[1][20..22].fill(2);
            for round in 0..2 {
                let mut write = WriteBack::new(&mut host, limit);
                for (index, (written, guest)) in written.iter_mut().zip(&mut guests).enumerate() {
                    let id = object(u32::try_from(index).unwrap() + 1);
                    written.write_changed(id, guest, &mut write).unwrap();
                }
                write.finish().unwrap();
                let taken = write.take_written(|id, at, bytes| {
                    written[id.get() as usize - 1].written(at, bytes);
                });
                taken.unwrap();
                let expected = if round == 0 { &writes[..] } else { &[] };
                assert_eq!(
                    host.writes, expected,
                    "round {round} with a limit of {limit}"
                );
                host.writes.clear();
            }
            host.assert_written(1, &guests[0]);
            host.assert_written(2, &guests[1]);
        }
    }

    #[test]
    fn a_read_back_takes_as_few_requests_as_the_changes_fit_in() {
        let len = 4 << 20;
        let objects = [(object(1), len as u64), (object(2), len as u64)];
        for (limit, reads) in [(32 << 20, 1), (1 << 20, 16)] {
            let mut host = Host::new(&[len, len]);
            let read = read_changed(&mut host, &objects, limit).unwrap();
            assert_eq!(host.reads_of_changes, reads, "with a limit of {limit}");
            assert_eq!(read.len(), 2);
            for (id, changed) in read {
                let mut written = Written::zeroed(len as u64).unwrap();
                let mut guest = vec![0; len];
                written.apply(changed, &mut guest).unwrap();
                for (index, block) in guest.chunks(CHANGE_BLOCK).enumerate() {
                    let expected = if index % 2 == 0 { 7 } else { 0 };
                    assert!(
                        block.iter().all(|byte| *byte == expected),
                        "{id:?}, {index}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_ranges_of_a_read_back_fill_each_request_within_the_limit() {
        let lists = requests(&[(object(1), 3000), (object(2), 100)], 1024).unwrap();
        let lists: Vec<Vec<(u32, u64, u32)>> = lists
            .iter()
            .map(|list| {
                let ranges = list.iter();
                ranges
                    .map(|range| (range.object.get(), range.offset, range.len))
                    .collect()
            })
            .collect();
        let half = |index: u64| vec![(1, index * 512, 512)];
        let expected = [
            half(0),
            half(1),
            half(2),
            half(3),
            half(4),
            vec![(1, 2560, 440), (2, 0, 100)],
        ];
        assert_eq!(lists, expected);
    }

    #[test]
    fn a_read_back_fails_on_a_change_outside_its_ranges() {
        let mut host = Host::new(&[4096]);
        host.stray = true;
        let read = read_changed(&mut host, &[(object(1), 4096)], TRANSFER_LEN);
        assert!(matches!(read, Err(CallError::Refused(Errno::EIO))));
    }

    #[test]
    fn the_runs_that_differ_end_at_the_bytes_that_differ_whatever_the_slices() {
        let last = vec![0; 3 * COMPARED + 5];
        let mut now = last.clone();
        let changed = [
            0,
            COMPARED - 1,
            COMPARED,
            2 * COMPARED - 2,
            3 * COMPARED + 4,
        ];
        for index in changed {
            now[index] = 1;
        }
        now[COMPARED + 3..COMPARED + 7].fill(2);
        let expected = [
            0..1,
            COMPARED - 1..COMPARED + 1,
            COMPARED + 3..COMPARED + 7,
            2 * COMPARED - 2..2 * COMPARED - 1,
            3 * COMPARED + 4..3 * COMPARED + 5,
        ];
        assert_eq!(differing(&now, &last), expected);
        assert_eq!(differing(&last, &last), []);
    }

    #[test]
    fn the_gpu_takes_the_bytes_that_only_it_changed() {
        let last = [0, 0, 0, 0, 0, 0];
        let guest = [0, 1, 0, 0, 2, 0];
        let new = [3, 3, 0, 3, 3, 3];
        assert_eq!(taken(&guest, &last, &new), [0..1, 3..4, 5..6]);
        assert_eq!(taken(&last, &last, &last), []);
    }
}
