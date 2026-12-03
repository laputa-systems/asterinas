// SPDX-License-Identifier: MPL-2.0

use super::std::{
    env,
    fs::File,
    io::{self, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

use alloc::vec::Vec;

use super::Image;
use super::super::{
    BlockReader, Error, PreparedReplay, ReverseMapReplay, SECTOR_SIZE, Staged, Superblock,
    be32, be64, checksum, log, prepare_replay, prepare_rmap_append, read_log, rmap, stage_transactions,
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
