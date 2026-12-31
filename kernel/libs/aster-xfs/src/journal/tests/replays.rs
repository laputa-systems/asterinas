// SPDX-License-Identifier: MPL-2.0

//! Recovery of a volume on which Linux stopped in the middle of much work.

use super::{*, creations::{checked, file, root}};
use crate::log::full_buffer_item;

#[test]
fn an_interrupted_replay_of_much_work_ends_the_same() {
    let mut device = Device::with_fixture("workload", Sectors::new());
    let replay = prepare_replay(&device.superblock(), &device).unwrap();
    assert!(replay.writes().count() > 100);
    device.recover();
    checked(&device);
    for cut in 0..device.cuts.len() - 1 {
        for stride in 1..=6 {
            for part in 0..stride {
                let mut stopped = device.keeping(cut, |index| (index / stride) % stride == part);
                stopped.recover();
                for (offset, bytes) in replay.writes() {
                    assert!(stopped.read_at(offset, SECTOR).unwrap() == bytes, "cut {cut}, part {part} of {stride}, offset {offset}");
                }
            }
        }
    }
}

/// Returns a log item for one 128-byte chunk of a directory block.
fn chunk_item(offset: u64, buffer_type: u8, block: &[u8], chunk: usize) -> LogItem {
    let mut item = full_buffer_item(offset, buffer_type, block).unwrap();
    item.regions[0][20..24].copy_from_slice(&(1u32 << chunk).to_le_bytes());
    item.regions[1] = block[chunk * 128..][..128].to_vec();
    item
}

/// Puts transactions in the log that no home sector has yet.
fn log_transactions(device: &mut Device, all: &[&[LogItem]]) {
    let superblock = device.superblock();
    let first = Journal::open(device).unwrap().head.unwrap();
    let log_offset = superblock.fsb_offset(superblock.log_start).unwrap();
    let blocks = device.log().len() / SECTOR;
    let mut head = first;
    for (index, items) in all.iter().enumerate() {
        let mut header = [0; 16];
        header[0..4].copy_from_slice(&TRANSACTION_MAGIC.to_le_bytes());
        header[4..8].copy_from_slice(&40u32.to_le_bytes());
        let mut regions = vec![(1, Vec::new()), (0, header.to_vec())];
        regions.extend(items.iter().flat_map(|item| item.regions.iter().map(|region| (0, region.clone()))));
        regions.push((2, Vec::new()));
        let operations: Vec<_> = regions.iter()
            .map(|(flags, region)| LogOperation { transaction: 100 + index as u32, client: 0x69, flags: *flags, region }).collect();
        let record = log::encode_record(blocks, head, first.lsn(), &superblock.filesystem_uuid, &operations).unwrap();
        head = record.next;
        device.durable.extend(log::device_sectors(log_offset, record.sectors));
    }
    device.cuts = vec![device.durable.clone()];
}

#[test]
fn a_replayed_block_must_belong_to_the_file_that_it_names() {
    let mut device = Device::with_fixture("dirs", Sectors::new());
    let superblock = device.superblock();
    let directory = superblock.read_dir(&device, &superblock.read_root(&device).unwrap()).unwrap().into_iter().map(|entry| superblock.read_inode(&device, entry.inode).unwrap())
        .find(|inode| inode.mode & 0xf000 == 0x4000 && !inode.is_local()).unwrap();
    let home = superblock.fsb_offset(superblock.extents(&device, &directory).unwrap()[0].physical).unwrap();
    let mut block = device.read_at(home, 4096).unwrap();
    let kind = if be32(&block, 0) == Ok(0x5844_4233) { 10 } else { 11 };
    let unchanged = device.durable.clone();
    log_transactions(&mut device, &[&[full_buffer_item(home, kind, &block).unwrap()]]);
    prepare_replay(&superblock, &device).unwrap();

    // The root directory exists, but does not have this block.
    block[40..48].copy_from_slice(&root(&device).to_be_bytes());
    device.durable = unchanged;
    log_transactions(&mut device, &[&[full_buffer_item(home, kind, &block).unwrap()]]);
    assert!(matches!(prepare_replay(&superblock, &device), Err(Error::Corrupt)));
}

#[test]
fn an_interrupted_replay_of_a_block_that_changed_its_type_ends_the_same() {
    let mut device = Device::clean();
    let root = root(&device);
    let superblock = device.superblock();
    let mut journal = Journal::open(&device).unwrap();
    let mut single = device.durable.clone();
    let grown = (0..400).any(|index| {
        single = device.durable.clone();
        journal.create(&mut device, file(root, std::format!("a-rather-long-file-name-{index:04}").as_bytes())).unwrap();
        // The index of the block moves to another one.
        superblock.extents(&device, &superblock.read_inode(&device, root).unwrap()).unwrap().len() == 2
    });
    assert!(grown);
    let mut single = Device::with(single);
    let extents = superblock.extents(&device, &superblock.read_inode(&device, root).unwrap()).unwrap();
    let home = superblock.fsb_offset(extents[0].physical).unwrap();
    let [old, new] = [&single, &device].map(|device: &Device| device.read_at(home, 4096).unwrap());
    assert_eq!([be32(&old, 0), be32(&new, 0)], [Ok(0x5844_4233), Ok(0x5844_4433)]);
    let growth = transactions(&device.log(), &superblock.filesystem_uuid).unwrap().pop().unwrap();
    single.recover();
    let mut device = single;
    let first = [chunk_item(home, 10, &old, 9)];
    let written = device.durable.clone();
    log_transactions(&mut device, &[&first, &growth.items]);
    let stored: Vec<_> = prepare_replay(&superblock, &device).unwrap().writes().map(|(offset, bytes)| (offset, bytes.try_into().unwrap())).collect();
    // Now the volume has the changes of these transactions, but not of the last one, which names another inode.
    device.durable = written;
    let position = superblock.read_dir(&device, &superblock.read_inode(&device, root).unwrap()).unwrap().into_iter()
        .map(|entry| entry.offset as usize * 8).find(|position| *position > 1024 && position % 128 <= 120).unwrap();
    let mut last = new;
    last[position + 7] ^= 1;
    log_transactions(&mut device, &[&first, &growth.items, &[chunk_item(home, 11, &last, position / 128)]]);
    device.durable.extend(stored);
    device.cuts = vec![device.durable.clone()];
    let replay = prepare_replay(&superblock, &device).unwrap();
    device.recover();
    for cut in 0..device.cuts.len() - 1 {
        for mut stopped in device.sampled(cut) {
            stopped.recover();
            for (offset, bytes) in replay.writes() { assert!(stopped.read_at(offset, SECTOR).unwrap() == bytes, "cut {cut}, offset {offset}"); }
        }
    }
}
