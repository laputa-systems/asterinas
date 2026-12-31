// SPDX-License-Identifier: MPL-2.0

extern crate std;

use std::{fs::File, io::{Read, Seek, SeekFrom}, path::PathBuf, sync::Mutex};

use alloc::{collections::BTreeMap, vec::Vec};

use super::*;
use crate::{
    log::{decode_inode_item, decode_record, discover, prepare_inode_update, transactions},
    recovery::prepare_replay,
    space::{Request, Space}, Extent,
};

mod attributes;
mod clones;
mod creations;
mod extent_trees;
mod links;
mod preallocations;
mod punches;
mod removals;
mod renames;
mod replays;
mod resizes;
mod shared;
mod staging;
mod trees;
mod writes;
mod xattrs;

type Sectors = BTreeMap<u64, [u8; SECTOR]>;

const CTIME: Timestamp = Timestamp { seconds: 1_800_000_000, nanoseconds: 123_456_789 };

fn chmod(permissions: u16) -> AttributeChange {
    AttributeChange { permissions: Some(permissions), ctime: Some(CTIME), ..Default::default() }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Fault {
    None,
    Write(usize),
    Flush(usize),
}

/// A fixture behind a volatile write cache that records each durable state.
struct Device {
    fixture: &'static str,
    image: Mutex<File>,
    durable: Sectors,
    cache: Sectors,
    fault: Fault,
    writes: usize,
    flushes: usize,
    /// The durable states so far, unless a test turns this off to save time.
    cuts: Vec<Sectors>,
    keeps_cuts: bool,
}

impl Device {
    fn clean() -> Self { Self::with(Sectors::new()) }

    fn with(durable: Sectors) -> Self { Self::with_fixture("clean", durable) }

    fn with_fixture(fixture: &'static str, durable: Sectors) -> Self {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../target/qualification/inputs/xfs").join(fixture).with_extension("xfs");
        let image = File::open(path).expect("build XFS fixtures before testing");
        Self {
            fixture,
            image: Mutex::new(image), durable: durable.clone(), cache: Sectors::new(),
            fault: Fault::None, writes: 0, flushes: 0, cuts: vec![durable], keeps_cuts: true,
        }
    }

    /// Returns a device whose log was used up to a clean unmount record that ends before `head`.
    fn clean_at(head: usize) -> Self {
        let mut device = Self::clean();
        let superblock = device.superblock();
        let log_offset = superblock.fsb_offset(superblock.log_start).unwrap();
        let blocks = device.log().len() / SECTOR;
        let mut used = [0; SECTOR];
        used[..4].copy_from_slice(&1u32.to_be_bytes());
        let last = LogHead { block: head - 2, cycle: 1, previous: head - 4 };
        let unmount = log::encode_unmount_record(blocks, last, last.lsn(), &superblock.filesystem_uuid).unwrap();
        let sectors = (0..last.block).map(|block| (block, used)).chain(unmount.sectors).collect();
        device.durable.extend(log::device_sectors(log_offset, sectors));
        device.cuts = vec![device.durable.clone()];
        device
    }

    fn crash(&self, cut: usize) -> Self { Self::with_fixture(self.fixture, self.cuts[cut].clone()) }

    fn superblock(&self) -> Superblock {
        Superblock::decode(&self.read_at(0, SECTOR).unwrap(), MountMode::ReadOnly).unwrap()
    }

    fn log(&self) -> Vec<u8> {
        let superblock = self.superblock();
        read_log(&superblock, self, superblock.fsb_offset(superblock.log_start).unwrap()).unwrap()
    }

    fn marker(&self) -> u64 { self.named("marker") }

    /// Returns the inode of a file in the root directory.
    fn named(&self, name: &str) -> u64 {
        let superblock = self.superblock();
        let root = superblock.read_root(self).unwrap();
        superblock.read_dir(self, &root).unwrap().into_iter().find(|entry| entry.name == name.as_bytes()).unwrap().inode
    }

    fn inode_bytes(&self, inode: u64) -> Vec<u8> {
        let superblock = self.superblock();
        self.read_at(superblock.inode_offset(inode).unwrap(), usize::from(superblock.inode_size)).unwrap()
    }

    fn recover(&mut self) {
        prepare_replay(&self.superblock(), self).unwrap().publish(self).unwrap();
    }

    /// Changes a mode and unmounts, as the first writer of this device.
    fn change_mode(&mut self, inode: u64, permissions: u16) {
        let mut journal = Journal::open(self).unwrap();
        journal.set_attributes(self, inode, chmod(permissions)).unwrap();
        journal.close(self).unwrap();
    }

    /// Returns each state that a crash between two cuts can leave behind.
    fn torn(&self, cut: usize) -> impl Iterator<Item = Self> {
        let count = self.written(cut).len();
        (0..1usize << count).map(move |kept| self.keeping(cut, |index| kept & (1 << index) != 0))
    }

    /// Returns the states between two cuts in which at most one sector is missing or at most one is there.
    ///
    /// They stand for the other mixtures of a large write, which are too many.
    fn sampled(&self, cut: usize) -> impl Iterator<Item = Self> {
        let count = self.written(cut).len();
        [true, false].into_iter().flat_map(move |kept| (0..=count).map(move |odd| self.keeping(cut, |index| (index == odd) != kept)))
    }

    fn written(&self, cut: usize) -> Vec<(u64, [u8; SECTOR])> {
        self.cuts[cut + 1].iter().filter(|(offset, bytes)| self.cuts[cut].get(offset) != Some(*bytes)).map(|(&offset, &bytes)| (offset, bytes)).collect()
    }

    fn keeping(&self, cut: usize, keeps: impl Fn(usize) -> bool) -> Self {
        let mut device = self.crash(cut);
        device.durable.extend(self.written(cut).into_iter().enumerate().filter(|(index, _)| keeps(*index)).map(|(_, sector)| sector));
        device.cuts = vec![device.durable.clone()];
        device
    }
}

/// An allocation in one group and the metadata that records it.
struct Allocation {
    extent: Extent,
    buffers: Vec<LoggedBuffer>,
}

fn allocate(superblock: &Superblock, device: &Device, agno: u32, request: &Request) -> Result<Option<Allocation>, Error> {
    let mut space = Space::new(superblock, device);
    let Some(extent) = space.allocate_in(agno, request)? else { return Ok(None) };
    Ok(Some(Allocation { extent, buffers: space.into_update()?.buffers }))
}

fn free_extent(superblock: &Superblock, device: &Device, inode: u64, extent: &Extent) -> Result<Vec<LoggedBuffer>, Error> {
    let mut space = Space::new(superblock, device);
    space.free(inode, extent)?;
    Ok(space.into_update()?.buffers)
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

impl SectorDevice for Device {
    fn write_sector(&mut self, offset: u64, bytes: &[u8; SECTOR]) -> Result<(), Error> {
        self.writes += 1;
        if self.fault == Fault::Write(self.writes) { return Err(Error::Io); }
        self.cache.insert(offset, *bytes);
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Error> {
        self.flushes += 1;
        if self.fault == Fault::Flush(self.flushes) { return Err(Error::Io); }
        self.durable.append(&mut self.cache);
        if self.keeps_cuts { self.cuts.push(self.durable.clone()); }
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
    journal.set_attributes(&mut device, inode, chmod(0o640)).unwrap();
    assert_eq!((device.writes, device.flushes), (3, 2));
    assert_eq!(discover(&device.log(), &uuid), Ok(LogState::NeedsReplay { head: 4, tail: 2 }));
    journal.close(&mut device).unwrap();
    assert_eq!((device.writes, device.flushes), (5, 3));
    assert_eq!(journal.close(&mut device), Err(JournalError::ShutDown));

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
    journal.set_attributes(&mut device, inode, chmod(0o640)).unwrap();
    let committed = device.crash(1);
    assert_eq!(committed.durable.len(), 2);
    assert!(prepare_replay(&committed.superblock(), &committed).unwrap().is_needed());

    for (&offset, &sector) in &committed.durable {
        let mut torn = Device::with(Sectors::from([(offset, sector)]));
        let sb = torn.superblock();
        let replay = prepare_replay(&sb, &torn).unwrap();
        assert_eq!(replay.writes().count(), 0);
        assert!(!replay.is_needed());
        assert_eq!(torn.inode_bytes(inode), old);
        assert_eq!(sb.read_inode(&torn, inode).unwrap().mode, 0o100644);
        assert_eq!(Journal::open(&torn).unwrap_err(), Error::NeedsRecovery);
        torn.recover();
        Journal::open(&torn).unwrap().set_attributes(&mut torn, inode, chmod(0o600)).unwrap();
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
    journal.set_attributes(&mut device, inode, chmod(0o640)).unwrap();
    journal.set_attributes(&mut device, inode, chmod(0o604)).unwrap();
    for (cut, block, state, mode) in [
        (1, 2, LogState::Clean { head: 2 }, 0o100644), (3, 4, LogState::NeedsReplay { head: 4, tail: 2 }, 0o100640),
    ] {
        let mut torn = device.crash(cut);
        torn.durable.get_mut(&(log_offset + ((block + 1) * SECTOR) as u64)).unwrap()[100] ^= 1;
        assert_eq!(discover(&torn.log(), &uuid), Ok(state));
        assert_eq!(Journal::open(&torn).unwrap_err(), Error::NeedsRecovery);
        torn.recover();
        assert_eq!(superblock.read_inode(&torn, inode).unwrap().mode, mode);
        Journal::open(&torn).unwrap().set_attributes(&mut torn, inode, chmod(0o600)).unwrap();
        assert_eq!(superblock.read_inode(&torn, inode).unwrap().mode, 0o100600);
    }
}

#[test]
fn keeps_records_written_over_the_start_of_a_longer_torn_one() {
    let blocks = Device::clean().log().len() / SECTOR;
    for start in [6, blocks - 1, blocks] {
        let mut device = Device::clean_at(start);
        let superblock = device.superblock();
        let uuid = superblock.filesystem_uuid;
        let log_offset = superblock.fsb_offset(superblock.log_start).unwrap();
        let inode = device.marker();
        let head = Journal::open(&device).unwrap().head.unwrap();
        let region = [1; 20 * SECTOR];
        let long = log::encode_record(blocks, head, head.lsn(), &uuid, &[LogOperation {
            transaction: 9, client: TRANSACTION_CLIENT, flags: 0, region: &region,
        }]).unwrap();
        let mut torn = log::device_sectors(log_offset, long.sectors);
        torn.remove(5);
        device.durable.extend(torn);

        assert_eq!(discover(&device.log(), &uuid), Ok(LogState::Clean { head: head.block }));
        assert_eq!(Journal::open(&device).unwrap_err(), Error::NeedsRecovery);
        device.recover();
        Journal::open(&device).unwrap().set_attributes(&mut device, inode, chmod(0o600)).unwrap();
        let [transaction]: [_; 1] = transactions(&device.log(), &uuid).unwrap().try_into().unwrap();
        assert_eq!(transaction.lsn, head.lsn());
    }
}

#[test]
fn recovers_from_every_torn_state_of_a_mode_change() {
    let mut device = Device::clean();
    let inode = device.marker();
    let old_mode = device.superblock().read_inode(&device, inode).unwrap().mode;
    device.change_mode(inode, 0o600);
    let record = device.torn(0);
    assert_eq!(record.count(), 4);
    for cut in 0..device.cuts.len() - 1 {
        for (state, mut crashed) in device.torn(cut).enumerate() {
            let expected = if (cut, state) == (0, 3) || cut > 0 { 0o100600 } else { old_mode };
            assert_eq!(Journal::admit(&crashed), Ok(()));
            crashed.recover();
            assert_eq!(crashed.superblock().read_inode(&crashed, inode).unwrap().mode, expected, "cut {cut}, state {state}");
            for again in 0..crashed.cuts.len() - 1 {
                for (partial, mut interrupted) in crashed.torn(again).enumerate() {
                    interrupted.recover();
                    assert_eq!(
                        interrupted.superblock().read_inode(&interrupted, inode).unwrap().mode, expected,
                        "cut {cut}, state {state}, recovery cut {again}, state {partial}",
                    );
                    assert!(Journal::open(&interrupted).is_ok());
                }
            }
            crashed.writes = 0;
            crashed.recover();
            assert_eq!(crashed.writes, 0, "cut {cut}, state {state}");
            crashed.change_mode(inode, 0o644);
            assert_eq!(crashed.superblock().read_inode(&crashed, inode).unwrap().mode, 0o100644, "cut {cut}, state {state}");
        }
    }
}

#[test]
fn repeats_a_replay_whose_writes_were_never_flushed() {
    let mut writer = Device::clean();
    let inode = writer.marker();
    writer.change_mode(inode, 0o600);
    for failed in 1..=3 {
        let mut device = writer.crash(1);
        device.fault = Fault::Flush(failed);
        assert_eq!(prepare_replay(&device.superblock(), &device).unwrap().publish(&mut device), Err(Error::Io));
        device.fault = Fault::None;
        // The next mount reads the cached sectors, which a crash can still lose.
        device.recover();
        for cut in 0..device.cuts.len() - 1 {
            for (state, mut crashed) in device.torn(cut).enumerate() {
                crashed.recover();
                assert_eq!(
                    crashed.superblock().read_inode(&crashed, inode).unwrap().mode, 0o100600,
                    "failed flush {failed}, cut {cut}, state {state}",
                );
            }
        }
    }
}

#[test]
fn never_opens_a_torn_or_corrupt_unmount_record_as_clean() {
    let mut device = Device::clean();
    let uuid = device.superblock().filesystem_uuid;
    let inode = device.marker();
    let log_offset = device.superblock().fsb_offset(device.superblock().log_start).unwrap();
    device.change_mode(inode, 0o640);
    let mut states: Vec<_> = device.torn(2).collect();
    let complete = states.pop().unwrap();
    assert_eq!(discover(&complete.log(), &uuid), Ok(LogState::Clean { head: 6 }));
    let mut corrupt = device.crash(3);
    corrupt.durable.get_mut(&(log_offset + 5 * SECTOR as u64)).unwrap()[100] ^= 1;
    states.push(corrupt);
    for torn in states {
        assert_eq!(discover(&torn.log(), &uuid), Ok(LogState::NeedsReplay { head: 4, tail: 2 }));
        assert_eq!(Journal::open(&torn).unwrap_err(), Error::NeedsRecovery);
    }
}

#[test]
fn replays_only_the_last_of_several_mode_changes() {
    let mut device = Device::clean();
    let uuid = device.superblock().filesystem_uuid;
    let inode = device.marker();
    let mut journal = Journal::open(&device).unwrap();
    for permissions in [0o600, 0o640, 0o604] { journal.set_attributes(&mut device, inode, chmod(permissions)).unwrap(); }
    assert_eq!(discover(&device.log(), &uuid), Ok(LogState::NeedsReplay { head: 8, tail: 6 }));
    for (state, mut crashed) in device.torn(4).enumerate() {
        crashed.recover();
        let expected = if state == 3 { 0o100604 } else { 0o100640 };
        assert_eq!(crashed.superblock().read_inode(&crashed, inode).unwrap().mode, expected, "state {state}");
    }
}

#[test]
fn continues_from_a_clean_head_written_by_the_journal() {
    let mut device = Device::clean();
    let inode = device.marker();
    let uuid = device.superblock().filesystem_uuid;
    let old = device.inode_bytes(inode);
    device.change_mode(inode, 0o640);
    let mut journal = Journal::open(&device).unwrap();
    assert_eq!(journal.head, Some(LogHead { block: 6, cycle: 1, previous: 4 }));
    let root = device.superblock().root_inode;
    journal.set_attributes(&mut device, root, chmod(0o700)).unwrap();
    journal.set_attributes(&mut device, inode, chmod(0o604)).unwrap();
    journal.close(&mut device).unwrap();
    let log = device.log();
    assert_eq!(discover(&log, &uuid), Ok(LogState::Clean { head: 12 }));
    let record = decode_record(&log, 8, &uuid).unwrap();
    assert_eq!((record.lsn, record.tail_lsn, record.previous_block), (lsn(1, 8), lsn(1, 8), 6));
    let superblock = device.superblock();
    assert_eq!(superblock.read_root(&device).unwrap().mode, 0o40700);
    assert_eq!(superblock.read_inode(&device, inode).unwrap().mode, 0o100604);
    assert_eq!(be64(&device.inode_bytes(inode), 104).unwrap(), be64(&old, 104).unwrap() + 2);
}

#[test]
fn wraps_a_record_at_the_physical_log_end() {
    let blocks = Device::clean().log().len() / SECTOR;
    let mut device = Device::clean_at(blocks - 1);
    let uuid = device.superblock().filesystem_uuid;
    let inode = device.marker();
    let mut journal = Journal::open(&device).unwrap();
    assert_eq!(journal.head, Some(LogHead { block: blocks - 1, cycle: 1, previous: blocks - 3 }));
    journal.set_attributes(&mut device, inode, chmod(0o640)).unwrap();
    assert_eq!(journal.head, Some(LogHead { block: 1, cycle: 2, previous: blocks - 1 }));
    journal.close(&mut device).unwrap();
    let log = device.log();
    assert_eq!(be32(&log, 0).unwrap(), 2);
    let record = decode_record(&log, blocks - 1, &uuid).unwrap();
    assert_eq!((record.lsn, record.tail_lsn, record.previous_block), (lsn(1, blocks - 1), lsn(1, blocks - 1), blocks as u32 - 3));
    let unmount = decode_record(&log, 1, &uuid).unwrap();
    assert_eq!((unmount.lsn, unmount.tail_lsn, unmount.previous_block), (lsn(2, 1), lsn(1, blocks - 1), blocks as u32 - 1));
    assert_eq!(discover(&log, &uuid), Ok(LogState::Clean { head: 3 }));

    let mut committed = device.crash(1);
    let [transaction]: [_; 1] = transactions(&committed.log(), &uuid).unwrap().try_into().unwrap();
    assert_eq!(transaction.lsn, lsn(1, blocks - 1));
    committed.recover();
    assert_eq!(committed.superblock().read_inode(&committed, inode).unwrap().mode, 0o100640);
    assert_eq!(discover(&committed.log(), &uuid), Ok(LogState::Clean { head: 3 }));
}

#[test]
fn recovers_from_torn_records_at_the_physical_log_end() {
    let blocks = Device::clean().log().len() / SECTOR;
    for start in [blocks - 3, blocks - 2, blocks - 1] {
        let mut device = Device::clean_at(start);
        let inode = device.marker();
        device.change_mode(inode, 0o600);
        for cut in 0..device.cuts.len() - 1 {
            for (state, mut crashed) in device.torn(cut).enumerate() {
                let expected = if (cut, state) == (0, 3) || cut > 0 { 0o100600 } else { 0o100644 };
                crashed.recover();
                assert_eq!(crashed.superblock().read_inode(&crashed, inode).unwrap().mode, expected, "{start}, cut {cut}, state {state}");
                crashed.change_mode(inode, 0o640);
                assert_eq!(crashed.superblock().read_inode(&crashed, inode).unwrap().mode, 0o100640, "{start}, cut {cut}, state {state}");
            }
        }
    }
}

#[test]
fn refuses_unsupported_log_geometry_and_invalid_updates() {
    let mut device = Device::clean();
    let inode = device.marker();
    let mut sector: [u8; SECTOR] = device.read_at(0, SECTOR).unwrap().try_into().unwrap();
    sector[196..200].copy_from_slice(&4096u32.to_be_bytes());
    sector[224..228].fill(0);
    let crc = crc32c(0, &sector);
    sector[224..228].copy_from_slice(&crc.to_le_bytes());
    let unsupported = Device::with(Sectors::from([(0, sector)]));
    assert_eq!(Journal::admit(&unsupported), Err(Error::Unsupported));
    assert_eq!(Journal::open(&unsupported).unwrap_err(), Error::Unsupported);

    let mut journal = Journal::open(&device).unwrap();
    assert_eq!(journal.set_attributes(&mut device, inode, chmod(0o10000)), Err(JournalError::Refused(Error::Unsupported)));
    let invalid = Timestamp { seconds: 0, nanoseconds: 1_000_000_000 };
    assert_eq!(journal.set_attributes(&mut device, inode, AttributeChange { atime: Some(invalid), ..Default::default() }), Err(JournalError::Refused(Error::Unsupported)));
    assert_eq!(journal.set_attributes(&mut device, 0, chmod(0o640)), Err(JournalError::Refused(Error::Corrupt)));
    let unallocated = 191;
    assert_eq!(device.inode_bytes(unallocated)[..2], [0x49, 0x4e]);
    assert_eq!(journal.set_attributes(&mut device, unallocated, chmod(0o640)), Err(JournalError::Refused(Error::Corrupt)));
    assert_eq!((device.writes, journal.is_shut_down()), (0, false));
}

#[test]
fn shuts_down_after_a_failed_write_or_flush() {
    for (fault, committed) in [(Fault::Write(1), false), (Fault::Flush(1), false), (Fault::Write(3), true), (Fault::Flush(2), true)] {
        let mut device = Device::clean();
        let inode = device.marker();
        let old_mode = device.superblock().read_inode(&device, inode).unwrap().mode;
        device.fault = fault;
        let mut journal = Journal::open(&device).unwrap();
        assert_eq!(journal.set_attributes(&mut device, inode, chmod(0o640)), Err(JournalError::Interrupted { committed }));
        assert!(journal.is_shut_down());
        device.fault = Fault::None;
        assert_eq!(journal.set_attributes(&mut device, inode, chmod(0o640)), Err(JournalError::ShutDown));
        let mut durable = device.crash(device.cuts.len() - 1);
        durable.recover();
        let expected = if committed { 0o100640 } else { old_mode };
        assert_eq!(durable.superblock().read_inode(&durable, inode).unwrap().mode, expected);
    }
}

#[test]
fn replays_the_last_change_after_a_failed_unmount_record() {
    for fault in [Fault::Write(4), Fault::Write(5), Fault::Flush(3)] {
        let mut device = Device::clean();
        let inode = device.marker();
        device.fault = fault;
        let mut journal = Journal::open(&device).unwrap();
        journal.set_attributes(&mut device, inode, chmod(0o640)).unwrap();
        assert_eq!(journal.close(&mut device), Err(JournalError::Interrupted { committed: true }));
        assert_eq!(journal.set_attributes(&mut device, inode, chmod(0o600)), Err(JournalError::ShutDown));
        let mut durable = device.crash(device.cuts.len() - 1);
        durable.recover();
        assert_eq!(durable.superblock().read_inode(&durable, inode).unwrap().mode, 0o100640);
    }
}

#[test]
fn writes_nothing_when_closing_an_unused_journal() {
    let mut device = Device::clean();
    Journal::open(&device).unwrap().close(&mut device).unwrap();
    assert_eq!((device.writes, device.flushes), (0, 0));
}
