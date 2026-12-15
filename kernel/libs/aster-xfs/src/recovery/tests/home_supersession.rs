// SPDX-License-Identifier: MPL-2.0

use super::std::{
    env,
    fs::File,
    io::{self, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

use alloc::{collections::BTreeMap, vec::Vec};

use crate::AtomicSectorDevice;

use super::Image;
use super::super::{
    BlockReader, Error, PreparedReplay, ReverseMapReplay, RmapRecoveryDevice, SECTOR_SIZE, Staged, Superblock,
    be32, be64, checksum, log, prepare_replay, prepare_rmap_append, prepare_rmap_home, read_log,
    recover_rmap_unmaps,
    rmap, rmap_home, stage_replay, stage_transactions,
};

fn replay_with_final_rmap(
    superblock: &Superblock, reader: &impl BlockReader,
) -> Result<PreparedReplay, Error> {
    let log_offset = superblock.fsb_offset(superblock.log_start)?;
    let raw = read_log(superblock, reader, log_offset)?;
    let uuid = &superblock.filesystem_uuid;
    let (head, checkpoint) = log::prepare_clean_checkpoint(&raw, uuid)?.ok_or(Error::Unsupported)?;
    let transactions = log::transactions(&raw, uuid)?;
    let (last, earlier) = transactions.split_last().ok_or(Error::Unsupported)?;
    let [item] = last.items.as_slice() else {
        return Err(Error::Unsupported);
    };
    let full = log::decode_buffer_item(item)?;
    let log::BufferAction::Update { inode_buffer: false, buffer_type: 4, chunks } = full.action else {
        return Err(Error::Unsupported);
    };
    let [chunk] = chunks.as_slice() else {
        return Err(Error::Unsupported);
    };
    if chunk.offset != 0 || chunk.data.len() != log::RECOVERY_BUFFER_BYTES
        || full.bytes != log::RECOVERY_BUFFER_BYTES
        || be32(chunk.data, 0)? != 0x524d_4233
        || full.bytes != superblock.block_size as usize
    {
        return Err(Error::Unsupported);
    }
    let dispositions = log::buffer_cancellations(&transactions, superblock)?;
    if dispositions.last().map(|row| row.as_slice()) != Some(&[log::ReplayDisposition::Apply]) {
        return Err(Error::Unsupported);
    }
    let offset = full.block.checked_mul(SECTOR_SIZE as u64).ok_or(Error::Corrupt)?;
    let end = offset.checked_add(full.bytes as u64).ok_or(Error::Corrupt)?;
    let mut preceding_partials = 0;
    for (transaction, row) in earlier.iter().zip(dispositions) {
        for (item, disposition) in transaction.items.iter().zip(row) {
            if !item.regions[0].starts_with(&0x123cu16.to_le_bytes()) {
                continue;
            }
            let buffer = log::decode_buffer_item(item)?;
            let start = buffer.block.checked_mul(SECTOR_SIZE as u64).ok_or(Error::Corrupt)?;
            let buffer_end = start.checked_add(buffer.bytes as u64).ok_or(Error::Corrupt)?;
            if start >= end || offset >= buffer_end {
                continue;
            }
            if start != offset || buffer_end != end || transaction.lsn >= last.lsn
                || disposition != log::ReplayDisposition::Apply
                || !matches!(buffer.action, log::BufferAction::Update { inode_buffer: false, buffer_type: 4, chunks }
                    if chunks.iter().map(|chunk| chunk.data.len()).sum::<usize>() < buffer.bytes)
            {
                return Err(Error::Unsupported);
            }
            preceding_partials += 1;
        }
    }
    if preceding_partials == 0 {
        return Err(Error::Unsupported);
    }

    let canonical = log::prepare_buffer_update(superblock, item, chunk.data, last.lsn)?;
    let old = reader.read_at(offset, full.bytes).ok_or(Error::Io)?;
    if be32(&old, 0)? != be32(&canonical, 0)?
        || be64(&old, 16)? != be64(&canonical, 16)?
        || old.get(32..52) != canonical.get(32..52)
    {
        return Err(Error::Unsupported);
    }
    if checksum(&old, 52).is_ok() {
        let old_lsn = be64(&old, 24)?;
        if old_lsn > last.lsn || old_lsn == last.lsn && old != canonical {
            return Err(Error::Unsupported);
        }
    }
    let seeded = Staged {
        source: reader,
        superblock,
        writes: canonical.as_chunks::<SECTOR_SIZE>().0.iter().enumerate()
            .map(|(index, sector)| (full.block + index as u64, sector.to_vec())).collect(),
    };
    let block = offset / u64::from(superblock.block_size);
    let agno = u32::try_from(block / u64::from(superblock.ag_blocks)).map_err(|_| Error::Corrupt)?;
    let root = u32::try_from(block % u64::from(superblock.ag_blocks)).map_err(|_| Error::Corrupt)?;
    rmap::verify_redo_leaf(superblock, &seeded, agno, root, last.lsn)?;

    let checkpoint_offset = log_offset.checked_add((head * SECTOR_SIZE) as u64).ok_or(Error::Corrupt)?;
    let mut plan = stage_transactions(
        superblock, &seeded, ReverseMapReplay::Refuse, &transactions,
        (checkpoint_offset, checkpoint),
    )?;
    if plan.objects.iter().any(|&(start, size)| {
        (start, size) != (offset, full.bytes) && start < end
            && start.checked_add(size as u64).is_none_or(|other_end| offset < other_end)
    }) {
        return Err(Error::Unsupported);
    }
    let resulting = Staged { source: reader, superblock, writes: plan.writes };
    rmap::verify_redo_leaf(superblock, &resulting, agno, root, last.lsn)?;
    if resulting.read_at(offset, full.bytes).ok_or(Error::Io)? != canonical {
        return Err(Error::Unsupported);
    }
    plan.writes = resulting.writes;
    plan.restartable.insert((offset, full.bytes));
    Ok(plan)
}

fn export(
    output: Option<&Path>, name: &str, original: &Path, overlay: &Staged<'_, Image>,
) {
    let Some(directory) = output else { return; };
    let mut image = File::create_new(directory.join(name)).unwrap();
    io::copy(&mut File::open(original).unwrap(), &mut image).unwrap();
    for (&sector, bytes) in &overlay.writes {
        image.seek(SeekFrom::Start(sector * SECTOR_SIZE as u64)).unwrap();
        image.write_all(bytes).unwrap();
    }
}

#[test]
#[ignore = "requires the Linux-produced fragmented dirty and recovered XFS images"]
fn durable_full_rmap_redo_supersedes_partial_updates_after_every_home_cut() {
    let dirty = PathBuf::from(env::var_os("XFS_EXTFREE_FIXTURE").unwrap());
    let image = Image(Mutex::new(File::open(&dirty).unwrap()));
    let linux = Image(Mutex::new(File::open(env::var_os("XFS_EXTFREE_RECOVERED").unwrap()).unwrap()));
    let output = env::var_os("XFS_HOME_CUT_OUTPUT").map(PathBuf::from);
    let superblock = Superblock::decode(&image.read_at(0, SECTOR_SIZE).unwrap(), crate::MountMode::ReadOnly).unwrap();
    let home = 40 * SECTOR_SIZE as u64;
    assert_eq!(be64(&image.read_at(home, SECTOR_SIZE).unwrap(), 24), Ok(0));
    assert!(matches!(replay_with_final_rmap(&superblock, &image), Err(Error::Unsupported)));

    let append = prepare_rmap_append(&image, home).unwrap();
    let mut durable = Staged { source: &image, superblock: &superblock, writes: Default::default() };
    for (offset, payload) in append.payload_writes() {
        durable.writes.insert(offset / SECTOR_SIZE as u64, payload.to_vec());
    }
    let (offset, header) = append.publication_header();
    durable.writes.insert(offset / SECTOR_SIZE as u64, header.to_vec());

    let intact = prepare_replay(&superblock, &durable).unwrap();
    assert_eq!(intact.atomic_home_writes(&durable), Err(Error::Unsupported));
    let restartable = replay_with_final_rmap(&superblock, &durable).unwrap();
    assert_eq!(restartable.writes, intact.writes);
    assert_eq!(restartable.checkpoint(), intact.checkpoint());
    let writes = restartable.atomic_home_writes(&durable).unwrap();
    let home_end = home + log::RECOVERY_BUFFER_BYTES as u64;
    let rmap_writes: Vec<_> = writes.iter().copied()
        .filter(|(offset, _)| (home..home_end).contains(offset)).collect();
    assert_eq!(rmap_writes.iter().map(|(offset, _)| offset / SECTOR_SIZE as u64).collect::<Vec<_>>(), [40, 41, 42]);
    for (offset, bytes) in intact.writes() {
        if offset == 0 {
            continue;
        }
        let expected = linux.read_at(offset, bytes.len()).unwrap();
        if offset == home {
            assert_eq!(&bytes[..24], &expected[..24]);
            assert_eq!(&bytes[32..52], &expected[32..52]);
            assert_eq!(&bytes[56..], &expected[56..]);
        } else {
            assert_eq!(bytes, expected, "Linux reference sector at {offset}");
        }
    }

    for cut in 0..(1 << rmap_writes.len()) {
        let mut interrupted = Staged { source: &image, superblock: &superblock, writes: durable.writes.clone() };
        for (index, &(offset, bytes)) in rmap_writes.iter().enumerate() {
            if cut & (1 << index) != 0 {
                interrupted.stage(offset, bytes).unwrap();
            }
        }
        if cut != 0 && cut != (1 << rmap_writes.len()) - 1 {
            assert!(matches!(prepare_replay(&superblock, &interrupted), Err(Error::Corrupt)), "ordinary replay at cut {cut:#x}");
        }
        let resumed = replay_with_final_rmap(&superblock, &interrupted).unwrap();
        assert_eq!(resumed.writes, intact.writes, "staged sectors at cut {cut:#x}");
        assert_eq!(resumed.checkpoint(), intact.checkpoint());
        let remaining = resumed.atomic_home_writes(&interrupted).unwrap();
        let expected: Vec<_> = writes.iter().copied().filter(|(offset, _)| {
            rmap_writes.iter().position(|(rmap_offset, _)| rmap_offset == offset)
                .is_none_or(|index| cut & (1 << index) == 0)
        }).collect();
        assert_eq!(remaining, expected, "pending sectors at cut {cut:#x}");
        if cut == 0b010 {
            export(output.as_deref(), "old-header-partial-body.xfs", &dirty, &interrupted);
        }
    }

    for &(offset, bytes) in &writes {
        if offset != home {
            durable.stage(offset, bytes).unwrap();
        }
    }
    let current = Superblock::decode(&durable.read_at(0, SECTOR_SIZE).unwrap(), crate::MountMode::ReadOnly).unwrap();
    let pending_header = replay_with_final_rmap(&current, &durable).unwrap();
    assert_eq!(pending_header.atomic_home_writes(&durable).unwrap(), [rmap_writes[0]]);
    assert_eq!(be64(&durable.read_at(home, SECTOR_SIZE).unwrap(), 24), Ok(0));

    durable.stage(home, rmap_writes[0].1).unwrap();
    let resumed = replay_with_final_rmap(&current, &durable).unwrap();
    assert!(resumed.atomic_home_writes(&durable).unwrap().is_empty());
    let (checkpoint_offset, checkpoint) = resumed.checkpoint().unwrap();
    assert_eq!(Some((checkpoint_offset, checkpoint)), intact.checkpoint());
    for (index, sector) in checkpoint.as_chunks::<SECTOR_SIZE>().0.iter().enumerate() {
        durable.writes.insert(checkpoint_offset / SECTOR_SIZE as u64 + index as u64, sector.to_vec());
    }
    let clean = prepare_replay(&current, &durable).unwrap();
    assert!(clean.writes().next().is_none());
    assert!(clean.checkpoint().is_none());
    export(output.as_deref(), "checkpointed.xfs", &dirty, &durable);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HomeEvent {
    Write(u64),
    Checkpoint(u64),
    Flush,
}

struct HomeDevice<'a> {
    base: &'a dyn BlockReader,
    durable: BTreeMap<u64, [u8; SECTOR_SIZE]>,
    cache: BTreeMap<u64, [u8; SECTOR_SIZE]>,
    events: Vec<HomeEvent>,
    fail: Option<usize>,
    unsupported: Option<u64>,
    checkpoint_supported: bool,
    pending_checkpoint: bool,
}

impl<'a> HomeDevice<'a> {
    fn new(base: &'a dyn BlockReader) -> Self {
        Self {
            base, durable: BTreeMap::new(), cache: BTreeMap::new(),
            events: Vec::new(), fail: None, unsupported: None, checkpoint_supported: true,
            pending_checkpoint: false,
        }
    }

    fn event(&mut self, event: HomeEvent) -> Result<(), Error> {
        let index = self.events.len();
        self.events.push(event);
        if self.fail == Some(index) { Err(Error::Io) } else { Ok(()) }
    }

    fn crash(&mut self, persisted: usize) {
        if self.pending_checkpoint {
            assert_eq!(self.cache.len(), 2);
            assert!(persisted == 0 || persisted == 3);
            self.pending_checkpoint = false;
        }
        for (index, (offset, bytes)) in core::mem::take(&mut self.cache).into_iter().enumerate() {
            if persisted & (1 << index) != 0 {
                self.durable.insert(offset, bytes);
            }
        }
        self.events.clear();
        self.fail = None;
    }
}

impl BlockReader for HomeDevice<'_> {
    fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
        let mut output = self.base.read_at(offset, len)?;
        let end = offset.checked_add(len as u64)?;
        for (&start, bytes) in self.durable.iter().chain(&self.cache) {
            let begin = offset.max(start);
            let stop = end.min(start + SECTOR_SIZE as u64);
            if begin < stop {
                output[(begin - offset) as usize..(stop - offset) as usize]
                    .copy_from_slice(&bytes[(begin - start) as usize..(stop - start) as usize]);
            }
        }
        Some(output)
    }
}

impl AtomicSectorDevice for HomeDevice<'_> {
    fn supports_atomic_sector(&self, offset: u64) -> bool {
        offset.is_multiple_of(SECTOR_SIZE as u64) && self.unsupported != Some(offset)
    }

    fn write_atomic_sector(&mut self, offset: u64, bytes: &[u8; SECTOR_SIZE]) -> Result<(), Error> {
        self.cache.insert(offset, *bytes);
        self.event(HomeEvent::Write(offset))
    }

    fn flush(&mut self) -> Result<(), Error> {
        self.event(HomeEvent::Flush)?;
        self.durable.append(&mut self.cache);
        self.pending_checkpoint = false;
        Ok(())
    }
}

impl RmapRecoveryDevice for HomeDevice<'_> {
    fn supports_atomic_checkpoint(&self, offset: u64) -> bool {
        self.checkpoint_supported && offset.is_multiple_of(SECTOR_SIZE as u64)
    }

    fn write_atomic_checkpoint(&mut self, offset: u64, bytes: &[u8; 1024]) -> Result<(), Error> {
        assert!(self.cache.is_empty());
        for (index, sector) in bytes.as_chunks::<SECTOR_SIZE>().0.iter().enumerate() {
            self.cache.insert(offset + index as u64 * SECTOR_SIZE as u64, *sector);
        }
        self.pending_checkpoint = true;
        self.event(HomeEvent::Checkpoint(offset))
    }
}

fn published_log<'a>(image: &'a Image, superblock: &'a Superblock, home: u64) -> Staged<'a, Image> {
    let append = prepare_rmap_append(image, home).unwrap();
    let mut writes: BTreeMap<_, _> = append.payload_writes()
        .map(|(offset, payload)| (offset / SECTOR_SIZE as u64, payload.to_vec())).collect();
    let (offset, header) = append.publication_header();
    writes.insert(offset / SECTOR_SIZE as u64, header.to_vec());
    Staged { source: image, superblock, writes }
}

#[test]
#[ignore = "requires the Linux-produced fragmented dirty XFS image"]
fn orders_rmap_home_publication_across_write_and_flush_failures() {
    use HomeEvent::{Flush, Write};

    let dirty = PathBuf::from(env::var_os("XFS_EXTFREE_FIXTURE").unwrap());
    let output = env::var_os("XFS_HOME_PUBLICATION_OUTPUT").map(PathBuf::from);
    let image = Image(Mutex::new(File::open(&dirty).unwrap()));
    let superblock = Superblock::decode(&image.read_at(0, SECTOR_SIZE).unwrap(), crate::MountMode::ReadOnly).unwrap();
    let home = 40 * SECTOR_SIZE as u64;
    let body_first = home + SECTOR_SIZE as u64;
    let body_second = body_first + SECTOR_SIZE as u64;
    let published = published_log(&image, &superblock, home);
    let reference = replay_with_final_rmap(&superblock, &published).unwrap();
    let reference_view = Staged { source: &published, superblock: &superblock, writes: reference.writes };
    let expected_block = reference_view.read_at(home, log::RECOVERY_BUFFER_BYTES).unwrap();
    let events = [Write(body_first), Write(body_second), Flush, Write(home), Flush];

    let mut complete = HomeDevice::new(&published);
    prepare_rmap_home(&mut complete).unwrap().publish().unwrap();
    assert_eq!(complete.events, events);
    assert_eq!(complete.read_at(home, expected_block.len()).unwrap(), expected_block);
    assert_eq!(complete.durable.len(), 3);

    let mut unsupported = HomeDevice::new(&published);
    unsupported.unsupported = Some(home);
    assert!(matches!(prepare_rmap_home(&mut unsupported), Err(Error::Unsupported)));
    assert!(unsupported.events.is_empty());
    assert!(unsupported.cache.is_empty());

    for (failure, _) in events.iter().enumerate() {
        let mut probe = HomeDevice::new(&published);
        probe.fail = Some(failure);
        assert_eq!(prepare_rmap_home(&mut probe).unwrap().publish(), Err(Error::Io));
        assert_eq!(probe.events, events[..=failure]);
        let choices = 1 << probe.cache.len();

        for persisted in 0..choices {
            let mut interrupted = HomeDevice::new(&published);
            interrupted.fail = Some(failure);
            assert_eq!(prepare_rmap_home(&mut interrupted).unwrap().publish(), Err(Error::Io));
            interrupted.crash(persisted);
            if failure == 2 && persisted == 1 && output.is_some() {
                let mut writes = published.writes.clone();
                for (&offset, bytes) in &interrupted.durable {
                    writes.insert(offset / SECTOR_SIZE as u64, bytes.to_vec());
                }
                let cut = Staged { source: &image, superblock: &superblock, writes };
                export(output.as_deref(), "body-flush-failed.xfs", &dirty, &cut);
            }
            prepare_rmap_home(&mut interrupted).unwrap().publish().unwrap();
            assert_eq!(interrupted.durable, complete.durable, "failure {failure}, persisted {persisted:#b}");
            assert!(interrupted.cache.is_empty());
        }

        probe.events.clear();
        probe.fail = None;
        prepare_rmap_home(&mut probe).unwrap().publish().unwrap();
        assert_eq!(probe.durable, complete.durable, "cache-visible retry after failure {failure}");
        assert!(probe.cache.is_empty());
        if failure == 2 {
            assert_eq!(probe.events, [Flush, Write(home), Flush]);
        } else if failure >= 3 {
            assert_eq!(probe.events, [Flush]);
        }
    }
}

#[test]
#[ignore = "requires the Linux-produced fragmented and extent-free XFS logs"]
fn rejects_unproven_rmap_home_redo_before_writing() {
    let image = Image(Mutex::new(File::open(env::var_os("XFS_EXTFREE_FIXTURE").unwrap()).unwrap()));
    let superblock = Superblock::decode(&image.read_at(0, SECTOR_SIZE).unwrap(), crate::MountMode::ReadOnly).unwrap();
    let home = 40 * SECTOR_SIZE as u64;
    let published = published_log(&image, &superblock, home);
    let mut device = HomeDevice::new(&published);
    let reference = replay_with_final_rmap(&superblock, &published).unwrap();
    let reference_view = Staged { source: &published, superblock: &superblock, writes: reference.writes };
    let canonical = reference_view.read_at(home, log::RECOVERY_BUFFER_BYTES).unwrap();
    let old = image.read_at(home, canonical.len()).unwrap();
    let target = home..home + canonical.len() as u64;
    let raw = read_log(&superblock, &published, superblock.fsb_offset(superblock.log_start).unwrap()).unwrap();
    let mut original = log::transactions(&raw, &superblock.filesystem_uuid).unwrap();
    assert_eq!(rmap_home::verify_history(&superblock, &original, &target, &old, &canonical), Ok(rmap_home::History::WithoutIntents));
    let earliest = original.iter().find(|transaction| transaction.items.iter().any(|item| {
        log::decode_buffer_item(item).is_ok_and(|buffer| buffer.block == 40)
    })).unwrap().lsn;
    let mut newer_home = old.clone();
    newer_home[24..32].copy_from_slice(&earliest.to_be_bytes());
    assert_eq!(rmap_home::verify_history(&superblock, &original, &target, &newer_home, &canonical), Err(Error::Unsupported));

    device.cache.insert(home, canonical[..SECTOR_SIZE].try_into().unwrap());
    assert!(matches!(prepare_rmap_home(&mut device), Err(Error::Unsupported)));
    assert!(device.events.is_empty());

    let mut changed = canonical.clone();
    changed[7 * SECTOR_SIZE] ^= 1;
    assert_eq!(rmap_home::verify_history(&superblock, &original, &target, &old, &changed), Err(Error::Unsupported));

    let efi = Image(Mutex::new(File::open(env::var_os("XFS_EFI_FIXTURE").unwrap()).unwrap()));
    let efi_raw = read_log(&superblock, &efi, superblock.fsb_offset(superblock.log_start).unwrap()).unwrap();
    let efi_transactions = log::transactions(&efi_raw, &superblock.filesystem_uuid).unwrap();
    let intent = efi_transactions.into_iter().flat_map(|tx| tx.items)
        .find(|item| item.regions[0].starts_with(&0x1240u16.to_le_bytes())).unwrap();
    original[0].items.push(intent);
    assert_eq!(
        rmap_home::verify_history(&superblock, &original, &target, &canonical, &canonical),
        Ok(rmap_home::History::CompletedUnmaps),
    );
    let root = rmap::read_root(&superblock, &image, 0).unwrap();
    assert!(matches!(
        rmap_home::verify_unmaps(&superblock, &original, root, &canonical),
        Err(Error::Unsupported)
    ));

    original[0].items.pop();
    for cancel in [false, true] {
        let mut transactions = log::transactions(&raw, &superblock.filesystem_uuid).unwrap();
        let buffer = transactions.iter_mut().flat_map(|tx| &mut tx.items).find(|item| {
            log::decode_buffer_item(item).is_ok_and(|buffer| buffer.block == 40)
        }).unwrap();
        if cancel {
            buffer.regions.truncate(1);
            buffer.regions[0][2..4].copy_from_slice(&1u16.to_le_bytes());
            buffer.regions[0][4..6].copy_from_slice(&2u16.to_le_bytes());
        } else {
            buffer.regions[0][8..16].copy_from_slice(&39u64.to_le_bytes());
        }
        assert_eq!(rmap_home::verify_history(&superblock, &transactions, &target, &old, &canonical), Err(Error::Unsupported));
    }
}

#[test]
#[ignore = "requires Linux-produced fragmented RUI and recovered XFS images"]
fn proves_completed_rmap_unmaps_after_ordered_home_cuts() {
    let dirty = PathBuf::from(env::var_os("XFS_EFI_FIXTURE").unwrap());
    let linux = Image(Mutex::new(File::open(env::var_os("XFS_EFI_LINUX_RECOVERED").unwrap()).unwrap()));
    let image = Image(Mutex::new(File::open(&dirty).unwrap()));
    let superblock = Superblock::decode(&image.read_at(0, SECTOR_SIZE).unwrap(), crate::MountMode::ReadOnly).unwrap();
    let raw_offset = superblock.fsb_offset(superblock.log_start).unwrap();
    let raw = read_log(&superblock, &image, raw_offset).unwrap();
    let root = rmap::read_root(&superblock, &image, 0).unwrap();
    let home = root.offset;
    let home_sector = home / SECTOR_SIZE as u64;

    let validated = stage_replay(&superblock, &image, ReverseMapReplay::ValidateUnmaps).unwrap();
    let staged = Staged { source: &image, superblock: &superblock, writes: validated.writes };
    let before_append = staged.read_at(home, log::RECOVERY_BUFFER_BYTES).unwrap();
    assert_eq!(before_append, linux.read_at(home, before_append.len()).unwrap());

    let append = log::prepare_full_btree_append(&raw, &superblock.filesystem_uuid, home_sector, &before_append).unwrap();
    let mut writes = BTreeMap::new();
    writes.insert((raw_offset / SECTOR_SIZE as u64) + append.head as u64, append.header.to_vec());
    for (index, sector) in append.payload.iter().enumerate() {
        writes.insert((raw_offset / SECTOR_SIZE as u64) + append.head as u64 + index as u64 + 1, sector.to_vec());
    }
    let published = Staged { source: &image, superblock: &superblock, writes };
    let appended = read_log(&superblock, &published, raw_offset).unwrap();
    let transactions = log::transactions(&appended, &superblock.filesystem_uuid).unwrap();
    let last = transactions.last().unwrap();
    let canonical = log::prepare_buffer_update(&superblock, &last.items[0], &before_append, last.lsn).unwrap();
    let canonical_sectors = canonical.as_chunks::<SECTOR_SIZE>().0;
    assert!(matches!(prepare_replay(&superblock, &published), Err(Error::Unsupported)));

    let mut complete = HomeDevice::new(&published);
    prepare_rmap_home(&mut complete).unwrap().publish().unwrap();
    assert_eq!(
        complete.events,
        [
            HomeEvent::Write(home + 512), HomeEvent::Write(home + 1024), HomeEvent::Flush,
            HomeEvent::Write(home), HomeEvent::Flush,
        ],
    );
    assert_eq!(complete.read_at(home, canonical.len()).unwrap(), canonical);

    for body in 0..4 {
        let mut cut = HomeDevice::new(&published);
        for (index, sector) in canonical_sectors.iter().enumerate().take(3).skip(1) {
            if body & (1 << (index - 1)) != 0 {
                cut.durable.insert(home + index as u64 * SECTOR_SIZE as u64, *sector);
            }
        }
        prepare_rmap_home(&mut cut).unwrap().publish().unwrap();
        assert_eq!(cut.durable, complete.durable, "body persistence {body:#b}");
    }
    prepare_rmap_home(&mut complete).unwrap().publish().unwrap();
    assert!(matches!(prepare_replay(&superblock, &complete), Err(Error::Unsupported)));

    let target = home..home + canonical.len() as u64;
    for control in ["wrong logical offset", "missing old mappings", "changed AGF root"] {
        let mut history = log::transactions(&appended, &superblock.filesystem_uuid).unwrap();
        match control {
            "wrong logical offset" => {
                let intent = history.iter_mut().flat_map(|tx| &mut tx.items)
                    .find(|item| item.regions[0].starts_with(&0x1240u16.to_le_bytes())).unwrap();
                let file_block = u64::from_le_bytes(intent.regions[0][32..40].try_into().unwrap());
                intent.regions[0][32..40].copy_from_slice(&(file_block + 1).to_le_bytes());
            }
            "missing old mappings" => {
                for transaction in &mut history {
                    if transaction.items.iter().any(|item| item.regions[0].starts_with(&0x1241u16.to_le_bytes())) {
                        break;
                    }
                    transaction.items.retain(|item| {
                        !log::decode_buffer_item(item).is_ok_and(|buffer| buffer.block == home_sector)
                    });
                }
            }
            "changed AGF root" => {
                let agf = history.iter_mut().flat_map(|tx| &mut tx.items)
                    .find(|item| log::decode_buffer_item(item).is_ok_and(|buffer| {
                        buffer.block == root.agf_offset / SECTOR_SIZE as u64
                            && matches!(buffer.action, log::BufferAction::Update { chunks, .. } if chunks[0].offset == 0)
                    })).unwrap();
                agf.regions[1][24..28].copy_from_slice(&(root.root + 1).to_be_bytes());
            }
            _ => unreachable!(),
        }
        assert_eq!(
            rmap_home::verify_history(&superblock, &history, &target, &canonical, &canonical),
            Ok(rmap_home::History::CompletedUnmaps),
            "{control} must still have a matching terminal replay",
        );
        assert!(matches!(
            rmap_home::verify_unmaps(&superblock, &history, root, &canonical),
            Err(Error::Unsupported)
        ), "{control}");
    }

    let output = env::var_os("XFS_RUI_RESTART_OUTPUT").map(PathBuf::from);
    if output.is_some() {
        let mut writes = published.writes.clone();
        writes.insert(home_sector + 1, canonical_sectors[1].to_vec());
        let cut = Staged { source: &image, superblock: &superblock, writes };
        export(output.as_deref(), "rui-body-flush-failed.xfs", &dirty, &cut);
    }
}

#[test]
#[ignore = "requires Linux-produced fragmented RUI and recovered XFS images"]
fn coordinates_completed_rmap_recovery_through_the_clean_checkpoint() {
    use HomeEvent::{Checkpoint, Flush, Write};

    let dirty = PathBuf::from(env::var_os("XFS_EFI_FIXTURE").unwrap());
    let linux = Image(Mutex::new(File::open(env::var_os("XFS_EFI_LINUX_RECOVERED").unwrap()).unwrap()));
    let image = Image(Mutex::new(File::open(&dirty).unwrap()));
    let superblock = Superblock::decode(&image.read_at(0, SECTOR_SIZE).unwrap(), crate::MountMode::ReadOnly).unwrap();
    let log_offset = superblock.fsb_offset(superblock.log_start).unwrap();
    let home = rmap::read_root(&superblock, &image, 0).unwrap().offset;
    let before = stage_replay(&superblock, &image, ReverseMapReplay::ValidateUnmaps).unwrap();
    assert!(matches!(prepare_replay(&superblock, &image), Err(Error::Unsupported)));

    let mut complete = HomeDevice::new(&image);
    recover_rmap_unmaps(&mut complete).unwrap();
    assert!(complete.cache.is_empty());

    let mut old_raw = read_log(&superblock, &image, log_offset).unwrap();
    let log::LogState::NeedsReplay { head, .. } = log::discover(&old_raw, &superblock.filesystem_uuid).unwrap() else {
        panic!("expected dirty fixture");
    };
    let append_header = log_offset + head as u64 * SECTOR_SIZE as u64;
    let checkpoint = append_header + 10 * SECTOR_SIZE as u64;
    let prefix = complete.events[..17].to_vec();
    let mut expected_prefix: Vec<_> = (1..=9).map(|index| Write(append_header + index * 512)).collect();
    expected_prefix.extend([
        Flush, Write(append_header), Flush, Write(home + 512), Write(home + 1024), Flush, Write(home), Flush,
    ]);
    assert_eq!(prefix, expected_prefix);
    assert_eq!(complete.events[complete.events.len() - 3..], [Flush, Checkpoint(checkpoint), Flush]);
    let unrelated = &complete.events[17..complete.events.len() - 3];
    assert!(!unrelated.is_empty());
    assert!(unrelated.iter().all(|event| matches!(event, Write(offset) if *offset < log_offset
        && !(home..home + 4096).contains(offset))));

    let current = Superblock::decode(&complete.read_at(0, SECTOR_SIZE).unwrap(), crate::MountMode::ReadOnly).unwrap();
    let clean = prepare_replay(&current, &complete).unwrap();
    assert!(clean.checkpoint().is_none() && clean.writes().next().is_none());
    for (offset, _) in before.writes() {
        let mut recovered = complete.read_at(offset, SECTOR_SIZE).unwrap();
        let mut expected = linux.read_at(offset, SECTOR_SIZE).unwrap();
        match offset {
            0 => {
                assert_eq!(&recovered[176..178], &[0; 2]);
                assert_eq!(&expected[176..178], &[0; 2]);
                for quota_inode in [160, 168, 232] {
                    assert_eq!(be64(&recovered, quota_inode), Ok(0));
                    assert_eq!(be64(&expected, quota_inode), Ok(u64::MAX));
                    expected[quota_inode..quota_inode + 8].fill(0);
                }
                for range in [224..228, 240..248] {
                    recovered[range.clone()].fill(0);
                    expected[range].fill(0);
                }
            }
            offset if offset == home => {
                for range in [24..32, 52..56] {
                    recovered[range.clone()].fill(0);
                    expected[range].fill(0);
                }
            }
            _ => {}
        }
        assert_eq!(recovered, expected, "home sector {}", offset / 512);
    }

    let mut unsupported = HomeDevice::new(&image);
    unsupported.checkpoint_supported = false;
    assert_eq!(recover_rmap_unmaps(&mut unsupported), Err(Error::Unsupported));
    assert!(unsupported.events.is_empty() && unsupported.cache.is_empty());
    let mut unsupported = HomeDevice::new(&image);
    unsupported.unsupported = Some(match unrelated[0] { Write(offset) => offset, _ => unreachable!() });
    assert_eq!(recover_rmap_unmaps(&mut unsupported), Err(Error::Unsupported));
    assert!(unsupported.events.is_empty() && unsupported.cache.is_empty());

    let output = env::var_os("XFS_RUI_COORDINATOR_OUTPUT").map(PathBuf::from);
    for (failure, persisted) in [
        (9, 0b101101011), (10, 0), (10, 1), (11, 1), (14, 1), (15, 1),
        (17, 1), (complete.events.len() - 3, 1), (complete.events.len() - 2, 0),
        (complete.events.len() - 2, 3), (complete.events.len() - 1, 3),
    ] {
        let mut cut = HomeDevice::new(&image);
        cut.fail = Some(failure);
        assert_eq!(recover_rmap_unmaps(&mut cut), Err(Error::Io), "cut at {failure}");
        assert_eq!(cut.events, complete.events[..=failure]);
        cut.crash(persisted);
        if failure == 14 {
            assert!(matches!(prepare_replay(&superblock, &cut), Err(Error::Unsupported)));
        }
        if failure == 17 {
            let view = Staged {
                source: &image, superblock: &superblock,
                writes: cut.durable.iter().map(|(&offset, bytes)| (offset / 512, bytes.to_vec())).collect(),
            };
            export(output.as_deref(), "rui-unrelated-home-cut.xfs", &dirty, &view);
        }
        recover_rmap_unmaps(&mut cut).unwrap_or_else(|err| panic!("restart after {failure} ({persisted:#b}): {err:?}"));
        assert_eq!(cut.durable, complete.durable, "restart after {failure} with {persisted:#b} durable");
    }

    let mut pending = HomeDevice::new(&image);
    pending.fail = Some(complete.events.len() - 1);
    assert_eq!(recover_rmap_unmaps(&mut pending), Err(Error::Io));
    assert!(pending.pending_checkpoint);
    pending.fail = None;
    pending.events.clear();
    recover_rmap_unmaps(&mut pending).unwrap();
    assert_eq!(pending.durable, complete.durable);
    assert_eq!(pending.events, [Flush]);

    let view = Staged {
        source: &image, superblock: &superblock,
        writes: complete.durable.iter().map(|(&offset, bytes)| (offset / 512, bytes.to_vec())).collect(),
    };
    export(output.as_deref(), "rui-coordinator-checkpointed.xfs", &dirty, &view);

    let checkpoint_index = ((checkpoint - log_offset) / SECTOR_SIZE as u64) as usize;
    let log_bytes = complete.read_at(log_offset, old_raw.len()).unwrap();
    let end = (checkpoint_index + 2) * SECTOR_SIZE;
    old_raw[head * SECTOR_SIZE..end].copy_from_slice(&log_bytes[head * SECTOR_SIZE..end]);
    assert_eq!(old_raw, log_bytes);
}
