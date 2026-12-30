// SPDX-License-Identifier: MPL-2.0

extern crate std;

use std::{fs::File, io::{Read, Seek, SeekFrom}, path::PathBuf, sync::Mutex};

use alloc::collections::BTreeMap;

use super::*;
use crate::{
    log::{decode_inode_item, decode_record, discover, prepare_inode_update, transactions},
    recovery::prepare_replay,
};

type Sectors = BTreeMap<u64, [u8; SECTOR]>;

const CTIME: Timestamp = Timestamp { seconds: 1_800_000_000, nanoseconds: 123_456_789 };

#[derive(Clone, Copy, Eq, PartialEq)]
enum Fault {
    None,
    Write(usize),
    Flush(usize),
}

/// The clean fixture behind a volatile write cache that records each durable state.
struct Device {
    image: Mutex<File>,
    durable: Sectors,
    cache: Sectors,
    atomic: bool,
    fault: Fault,
    writes: usize,
    flushes: usize,
    cuts: Vec<Sectors>,
}

impl Device {
    fn clean() -> Self { Self::with(Sectors::new()) }

    fn with(durable: Sectors) -> Self {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../target/qualification/inputs/xfs/clean.xfs");
        let image = File::open(path).expect("build XFS fixtures before testing");
        Self {
            image: Mutex::new(image), durable: durable.clone(), cache: Sectors::new(), atomic: true,
            fault: Fault::None, writes: 0, flushes: 0, cuts: vec![durable],
        }
    }

    fn crash(&self, cut: usize) -> Self { Self::with(self.cuts[cut].clone()) }

    fn superblock(&self) -> Superblock {
        Superblock::decode(&self.read_at(0, SECTOR).unwrap(), MountMode::ReadOnly).unwrap()
    }

    fn log(&self) -> Vec<u8> {
        let superblock = self.superblock();
        read_log(&superblock, self, superblock.fsb_offset(superblock.log_start).unwrap()).unwrap()
    }

    fn marker(&self) -> u64 {
        let superblock = self.superblock();
        let root = superblock.read_root(self).unwrap();
        superblock.read_dir(self, &root).unwrap().into_iter().find(|entry| entry.name == b"marker").unwrap().inode
    }

    fn inode_bytes(&self, inode: u64) -> Vec<u8> {
        let superblock = self.superblock();
        self.read_at(superblock.inode_offset(inode).unwrap(), usize::from(superblock.inode_size)).unwrap()
    }

    fn recover(&mut self) {
        let replay = prepare_replay(&self.superblock(), self).unwrap();
        let writes: Vec<_> = replay.writes().map(|(offset, bytes)| (offset, bytes.to_vec())).collect();
        for (offset, bytes) in writes {
            self.write_atomic_sector(offset, bytes.as_slice().try_into().unwrap()).unwrap();
        }
        for (offset, bytes) in replay.stale_log_sectors() { self.write_atomic_sector(offset, bytes).unwrap(); }
        self.flush().unwrap();
        if let Some((offset, checkpoint)) = replay.checkpoint() {
            for (index, sector) in checkpoint.as_chunks::<SECTOR>().0.iter().enumerate() {
                self.write_atomic_sector(offset + (index * SECTOR) as u64, sector).unwrap();
            }
            self.flush().unwrap();
        }
    }
}

impl BlockReader for Device {
    fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
        let mut bytes = vec![0; len];
        let mut file = self.image.lock().ok()?;
        file.seek(SeekFrom::Start(offset)).ok()?;
        file.read_exact(&mut bytes).ok()?;
        let end = offset + len as u64;
        for layer in [&self.durable, &self.cache] {
            for (&start, sector) in layer.range(offset.saturating_sub(SECTOR as u64 - 1)..end) {
                let begin = offset.max(start);
                let stop = end.min(start + SECTOR as u64);
                if begin < stop {
                    bytes[(begin - offset) as usize..(stop - offset) as usize]
                        .copy_from_slice(&sector[(begin - start) as usize..(stop - start) as usize]);
                }
            }
        }
        Some(bytes)
    }
}

impl AtomicSectorDevice for Device {
    fn supports_atomic_sector(&self, offset: u64) -> bool { self.atomic && offset.is_multiple_of(SECTOR as u64) }

    fn write_atomic_sector(&mut self, offset: u64, bytes: &[u8; SECTOR]) -> Result<(), Error> {
        self.writes += 1;
        if self.fault == Fault::Write(self.writes) { return Err(Error::Io); }
        self.cache.insert(offset, *bytes);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Error> {
        self.flushes += 1;
        if self.fault == Fault::Flush(self.flushes) { return Err(Error::Io); }
        self.durable.append(&mut self.cache);
        self.cuts.push(self.durable.clone());
        Ok(())
    }
}

fn lsn(cycle: u64, block: usize) -> u64 { (cycle << 32) | block as u64 }

fn le64(bytes: &[u8], offset: usize) -> u64 { u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap()) }

#[test]
fn publishes_a_mode_change_that_recovery_decodes() {
    let mut device = Device::clean();
    let superblock = device.superblock();
    let uuid = superblock.filesystem_uuid;
    let inode = device.marker();
    let home = superblock.inode_offset(inode).unwrap();
    let old = device.inode_bytes(inode);
    let mut journal = Journal::open(&device).unwrap();
    journal.set_mode(&mut device, inode, 0o640, CTIME).unwrap();
    assert_eq!((device.writes, device.flushes), (5, 3));

    let log = device.log();
    assert_eq!(discover(&log, &uuid), Ok(LogState::Clean { head: 6 }));
    let record = decode_record(&log, 2, &uuid).unwrap();
    assert_eq!((record.lsn, record.tail_lsn, record.previous_block, record.operation_count), (lsn(1, 2), lsn(1, 2), 0, 5));
    let unmount = decode_record(&log, 4, &uuid).unwrap();
    assert_eq!((unmount.lsn, unmount.tail_lsn, unmount.previous_block, unmount.operation_count), (lsn(1, 4), lsn(1, 2), 2, 1));
    assert_eq!(unmount.operations().unwrap()[0].flags, 0x20);

    let committed = device.crash(1).log();
    let [transaction]: [_; 1] = transactions(&committed, &uuid).unwrap().try_into().unwrap();
    assert_eq!(transaction.lsn, lsn(1, 2));
    let [item]: [_; 1] = transaction.items.try_into().unwrap();
    let logged = decode_inode_item(&item, usize::from(superblock.inode_size)).unwrap();
    assert_eq!((logged.inode, logged.fields, logged.buffer_bytes, logged.data_fork, logged.attribute_fork), (inode, 1, 16384, None, None));
    assert_eq!(logged.block * 512 + logged.offset as u64, home);
    assert_eq!(logged.block % 32, 0);
    assert_eq!(u32::from_le_bytes(logged.core[96..100].try_into().unwrap()), u32::MAX);
    assert_eq!((&logged.core[100..104], le64(logged.core, 112)), (&[0; 4][..], 0));
    assert_eq!(le64(logged.core, 104), be64(&old, 104).unwrap() + 1);

    let published = device.inode_bytes(inode);
    assert_eq!(prepare_inode_update(&superblock, &item, &old, transaction.lsn).unwrap(), published);
    for (offset, (new, old)) in published.iter().zip(&old).enumerate() {
        if !matches!(offset, 2..4 | 48..56 | 100..120) { assert_eq!(new, old, "byte {offset} changed"); }
    }
    let raw = superblock.read_inode(&device, inode).unwrap();
    assert_eq!(raw.mode, 0o100640);
    assert_eq!((raw.ctime.seconds, raw.ctime.nanoseconds), (CTIME.seconds, CTIME.nanoseconds));
    assert_eq!(be64(&published, 104).unwrap(), be64(&old, 104).unwrap() + 1);
    assert_eq!(be64(&published, 112).unwrap(), lsn(1, 2));
}

#[test]
fn discards_either_sector_of_the_first_mode_change_without_writes() {
    let mut device = Device::clean();
    let inode = device.marker();
    let old = device.inode_bytes(inode);
    let mut journal = Journal::open(&device).unwrap();
    journal.set_mode(&mut device, inode, 0o640, CTIME).unwrap();
    let committed = device.crash(1);
    assert_eq!(committed.durable.len(), 2);
    assert!(prepare_replay(&committed.superblock(), &committed).unwrap().checkpoint().is_some());

    for (&offset, &sector) in &committed.durable {
        let mut torn = Device::with(Sectors::from([(offset, sector)]));
        let sb = torn.superblock();
        let replay = prepare_replay(&sb, &torn).unwrap();
        assert_eq!(replay.writes().count(), 0);
        assert!(replay.checkpoint().is_none());
        assert_eq!(torn.inode_bytes(inode), old);
        assert_eq!(sb.read_inode(&torn, inode).unwrap().mode, 0o100644);
        assert_eq!(Journal::open(&torn).unwrap_err(), Error::NeedsRecovery);
        torn.recover();
        Journal::open(&torn).unwrap().set_mode(&mut torn, inode, 0o600, CTIME).unwrap();
        assert_eq!(sb.read_inode(&torn, inode).unwrap().mode, 0o100600);
    }
}

#[test]
fn walks_back_from_a_record_with_a_bad_checksum() {
    let mut device = Device::clean();
    let superblock = device.superblock();
    let uuid = superblock.filesystem_uuid;
    let log_offset = superblock.fsb_offset(superblock.log_start).unwrap();
    let inode = device.marker();
    let mut journal = Journal::open(&device).unwrap();
    journal.set_mode(&mut device, inode, 0o640, CTIME).unwrap();
    journal.set_mode(&mut device, inode, 0o604, CTIME).unwrap();
    for (cut, block, mode) in [(1, 2, 0o100644), (4, 6, 0o100640)] {
        let mut torn = device.crash(cut);
        torn.durable.get_mut(&(log_offset + ((block + 1) * SECTOR) as u64)).unwrap()[100] ^= 1;
        assert_eq!(discover(&torn.log(), &uuid), Ok(LogState::Clean { head: block }));
        assert_eq!(Journal::open(&torn).unwrap_err(), Error::NeedsRecovery);
        torn.recover();
        assert_eq!(superblock.read_inode(&torn, inode).unwrap().mode, mode);
        Journal::open(&torn).unwrap().set_mode(&mut torn, inode, 0o600, CTIME).unwrap();
        assert_eq!(superblock.read_inode(&torn, inode).unwrap().mode, 0o100600);
    }
}

#[test]
fn keeps_records_written_over_the_start_of_a_longer_torn_one() {
    let blocks = Device::clean().log().len() / SECTOR;
    for start in [4, blocks - 3, blocks - 2] {
        let mut device = Device::clean();
        let superblock = device.superblock();
        let uuid = superblock.filesystem_uuid;
        let log_offset = superblock.fsb_offset(superblock.log_start).unwrap();
        let sector = |block: usize| log_offset + (block * SECTOR) as u64;
        let inode = device.marker();
        let mut used = [0; SECTOR];
        used[..4].copy_from_slice(&1u32.to_be_bytes());
        for block in 0..start { device.durable.insert(sector(block), used); }
        let clean = LogHead { block: start, cycle: 1, previous: start - 2 };
        let unmount = log::encode_unmount_record(blocks, clean, clean.lsn(), &uuid).unwrap();
        for (block, bytes) in unmount.sectors { device.durable.insert(sector(block), bytes); }
        let region = [1; 20 * SECTOR];
        let long = log::encode_record(blocks, unmount.next, unmount.next.lsn(), &uuid, &[LogOperation {
            transaction: 9, client: TRANSACTION_CLIENT, flags: 0, region: &region,
        }]).unwrap();
        for (index, (block, bytes)) in long.sectors.iter().enumerate() {
            if index != 5 { device.durable.insert(sector(*block), *bytes); }
        }

        assert_eq!(discover(&device.log(), &uuid), Ok(LogState::Clean { head: unmount.next.block }));
        assert_eq!(Journal::open(&device).unwrap_err(), Error::NeedsRecovery);
        device.recover();
        assert!(prepare_replay(&superblock, &device).unwrap().stale_log_sectors().next().is_none());
        Journal::open(&device).unwrap().set_mode(&mut device, inode, 0o600, CTIME).unwrap();
        let committed = device.crash(device.cuts.len() - 3);
        let [transaction]: [_; 1] = transactions(&committed.log(), &uuid).unwrap().try_into().unwrap();
        assert_eq!(transaction.lsn, unmount.next.lsn());
    }
}

#[test]
fn recovers_every_crash_cut_idempotently() {
    let mut device = Device::clean();
    let inode = device.marker();
    let old_mode = device.superblock().read_inode(&device, inode).unwrap().mode;
    Journal::open(&device).unwrap().set_mode(&mut device, inode, 0o600, CTIME).unwrap();
    for cut in 0..device.cuts.len() {
        let mut crashed = device.crash(cut);
        if matches!(cut, 1 | 2) {
            assert_eq!(Journal::admit(&crashed), Ok(()));
            assert_eq!(Journal::open(&crashed).unwrap_err(), Error::NeedsRecovery);
            let first = prepare_replay(&crashed.superblock(), &crashed).unwrap();
            let homes: Vec<_> = first.writes().map(|(offset, bytes)| (offset, bytes.to_vec())).collect();
            for (offset, bytes) in &homes {
                crashed.write_atomic_sector(*offset, bytes.as_slice().try_into().unwrap()).unwrap();
            }
            crashed.flush().unwrap();
            let again = prepare_replay(&crashed.superblock(), &crashed).unwrap();
            assert_eq!(again.writes().map(|(offset, bytes)| (offset, bytes.to_vec())).collect::<Vec<_>>(), homes);
            assert_eq!(again.checkpoint(), first.checkpoint());
        }
        crashed.recover();
        let superblock = crashed.superblock();
        let expected = if cut == 0 { old_mode } else { 0o100600 };
        assert_eq!(superblock.read_inode(&crashed, inode).unwrap().mode, expected, "cut {cut}");
        let replay = prepare_replay(&superblock, &crashed).unwrap();
        assert_eq!((replay.writes().count(), replay.checkpoint().is_none()), (0, true), "cut {cut}");
        Journal::open(&crashed).unwrap().set_mode(&mut crashed, inode, 0o644, CTIME).unwrap();
        assert_eq!(superblock.read_inode(&crashed, inode).unwrap().mode, 0o100644, "cut {cut}");
    }
}

#[test]
fn never_opens_a_torn_or_corrupt_unmount_record_as_clean() {
    let mut device = Device::clean();
    let uuid = device.superblock().filesystem_uuid;
    let inode = device.marker();
    let log_offset = device.superblock().fsb_offset(device.superblock().log_start).unwrap();
    Journal::open(&device).unwrap().set_mode(&mut device, inode, 0o640, CTIME).unwrap();
    let [header, data] = [4, 5].map(|block| log_offset + block * SECTOR as u64);
    let complete = device.cuts.last().unwrap().clone();
    for kept in [header, data] {
        let mut torn = device.crash(2);
        torn.durable.insert(kept, complete[&kept]);
        assert_eq!(discover(&torn.log(), &uuid), Ok(LogState::NeedsReplay { head: 4, tail: 2 }));
        assert_eq!(Journal::open(&torn).unwrap_err(), Error::NeedsRecovery);
        torn.recover();
        assert_eq!(torn.superblock().read_inode(&torn, inode).unwrap().mode, 0o100640);
        assert!(Journal::open(&torn).is_ok());
    }
    let mut corrupt = device.crash(3);
    let mut sector = complete[&data];
    sector[100] ^= 1;
    corrupt.durable.insert(data, sector);
    assert_eq!(discover(&corrupt.log(), &uuid), Ok(LogState::NeedsReplay { head: 4, tail: 2 }));
    assert!(Journal::open(&corrupt).is_err());
}

#[test]
fn continues_from_a_clean_head_written_by_the_journal() {
    let mut device = Device::clean();
    let inode = device.marker();
    let uuid = device.superblock().filesystem_uuid;
    let old = device.inode_bytes(inode);
    Journal::open(&device).unwrap().set_mode(&mut device, inode, 0o640, CTIME).unwrap();
    let mut journal = Journal::open(&device).unwrap();
    assert_eq!(journal.head, Some(LogHead { block: 6, cycle: 1, previous: 4 }));
    let root = device.superblock().root_inode;
    journal.set_mode(&mut device, root, 0o700, CTIME).unwrap();
    journal.set_mode(&mut device, inode, 0o604, CTIME).unwrap();
    let log = device.log();
    assert_eq!(discover(&log, &uuid), Ok(LogState::Clean { head: 14 }));
    let record = decode_record(&log, 10, &uuid).unwrap();
    assert_eq!((record.lsn, record.tail_lsn, record.previous_block), (lsn(1, 10), lsn(1, 10), 8));
    let superblock = device.superblock();
    assert_eq!(superblock.read_root(&device).unwrap().mode, 0o40700);
    assert_eq!(superblock.read_inode(&device, inode).unwrap().mode, 0o100604);
    assert_eq!(be64(&device.inode_bytes(inode), 104).unwrap(), be64(&old, 104).unwrap() + 2);
}

#[test]
fn wraps_a_record_at_the_physical_log_end() {
    let mut device = Device::clean();
    let superblock = device.superblock();
    let uuid = superblock.filesystem_uuid;
    let inode = device.marker();
    let log_offset = superblock.fsb_offset(superblock.log_start).unwrap();
    let blocks = device.log().len() / SECTOR;
    let mut used = [0; SECTOR];
    used[..4].copy_from_slice(&1u32.to_be_bytes());
    for block in 0..blocks - 3 {
        device.durable.insert(log_offset + (block * SECTOR) as u64, used);
    }
    let last = LogHead { block: blocks - 3, cycle: 1, previous: blocks - 5 };
    for (block, sector) in log::encode_unmount_record(blocks, last, last.lsn(), &uuid).unwrap().sectors {
        device.durable.insert(log_offset + (block * SECTOR) as u64, sector);
    }
    device.cuts = vec![device.durable.clone()];

    let mut journal = Journal::open(&device).unwrap();
    assert_eq!(journal.head, Some(LogHead { block: blocks - 1, cycle: 1, previous: blocks - 3 }));
    journal.set_mode(&mut device, inode, 0o640, CTIME).unwrap();
    let log = device.log();
    assert_eq!(be32(&log, 0).unwrap(), 2);
    let record = decode_record(&log, blocks - 1, &uuid).unwrap();
    assert_eq!((record.lsn, record.tail_lsn, record.previous_block), (lsn(1, blocks - 1), lsn(1, blocks - 1), blocks as u32 - 3));
    let unmount = decode_record(&log, 1, &uuid).unwrap();
    assert_eq!((unmount.lsn, unmount.tail_lsn, unmount.previous_block), (lsn(2, 1), lsn(1, blocks - 1), blocks as u32 - 1));
    assert_eq!(discover(&log, &uuid), Ok(LogState::Clean { head: 3 }));
    assert_eq!(journal.head, Some(LogHead { block: 3, cycle: 2, previous: 1 }));

    let mut committed = device.crash(1);
    let [transaction]: [_; 1] = transactions(&committed.log(), &uuid).unwrap().try_into().unwrap();
    assert_eq!(transaction.lsn, lsn(1, blocks - 1));
    committed.recover();
    assert_eq!(committed.superblock().read_inode(&committed, inode).unwrap().mode, 0o100640);
    assert_eq!(discover(&committed.log(), &uuid), Ok(LogState::Clean { head: 3 }));
}

#[test]
fn refuses_devices_without_atomic_sector_writes() {
    let mut device = Device::clean();
    let inode = device.marker();
    device.atomic = false;
    assert_eq!(Journal::admit(&device), Err(Error::Unsupported));
    assert_eq!(Journal::open(&device).unwrap_err(), Error::Unsupported);
    device.atomic = true;
    let mut journal = Journal::open(&device).unwrap();
    device.atomic = false;
    assert_eq!(journal.set_mode(&mut device, inode, 0o640, CTIME), Err(JournalError::Refused(Error::Unsupported)));
    assert_eq!((device.writes, journal.is_shut_down()), (0, false));
    device.atomic = true;
    journal.set_mode(&mut device, inode, 0o640, CTIME).unwrap();
}

#[test]
fn refuses_unsupported_log_geometry_and_invalid_updates() {
    let mut device = Device::clean();
    let inode = device.marker();
    let mut sector: [u8; SECTOR] = device.read_at(0, SECTOR).unwrap().try_into().unwrap();
    sector[196..200].copy_from_slice(&4096u32.to_be_bytes());
    sector[224..228].fill(0);
    let crc = crate::crc32c(0, &sector);
    sector[224..228].copy_from_slice(&crc.to_le_bytes());
    let unsupported = Device::with(Sectors::from([(0, sector)]));
    assert_eq!(Journal::admit(&unsupported), Err(Error::Unsupported));
    assert_eq!(Journal::open(&unsupported).unwrap_err(), Error::Unsupported);

    let mut journal = Journal::open(&device).unwrap();
    assert_eq!(journal.set_mode(&mut device, inode, 0o10000, CTIME), Err(JournalError::Refused(Error::Unsupported)));
    let invalid = Timestamp { seconds: 0, nanoseconds: 1_000_000_000 };
    assert_eq!(journal.set_mode(&mut device, inode, 0o640, invalid), Err(JournalError::Refused(Error::Unsupported)));
    assert_eq!(journal.set_mode(&mut device, 0, 0o640, CTIME), Err(JournalError::Refused(Error::Corrupt)));
    let unallocated = 191;
    assert_eq!(device.inode_bytes(unallocated)[..2], [0x49, 0x4e]);
    assert_eq!(journal.set_mode(&mut device, unallocated, 0o640, CTIME), Err(JournalError::Refused(Error::Unsupported)));
    assert_eq!((device.writes, journal.is_shut_down()), (0, false));
}

#[test]
fn shuts_down_after_a_failed_write_or_flush() {
    for (fault, committed) in [(Fault::Write(1), false), (Fault::Flush(1), false), (Fault::Flush(2), true), (Fault::Write(4), true)] {
        let mut device = Device::clean();
        let inode = device.marker();
        let old_mode = device.superblock().read_inode(&device, inode).unwrap().mode;
        device.fault = fault;
        let mut journal = Journal::open(&device).unwrap();
        assert_eq!(journal.set_mode(&mut device, inode, 0o640, CTIME), Err(JournalError::Interrupted { committed }));
        assert!(journal.is_shut_down());
        device.fault = Fault::None;
        assert_eq!(journal.set_mode(&mut device, inode, 0o640, CTIME), Err(JournalError::ShutDown));
        let mut durable = device.crash(device.cuts.len() - 1);
        durable.recover();
        let expected = if committed { 0o100640 } else { old_mode };
        assert_eq!(durable.superblock().read_inode(&durable, inode).unwrap().mode, expected);
    }
}
