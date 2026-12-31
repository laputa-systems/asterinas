// SPDX-License-Identifier: MPL-2.0

//! Blocks of copies that a crash of Linux interrupted.

use super::{*, creations::checked, removals::{deleted, has_leftovers, mount}, trees::UNFINISHED_COPY_OWNER};

/// Returns a volume on which Linux changed one block of each of three clones of `source` and stopped. One is deleted.
fn crashed() -> Device { Device::with_fixture("staging", Sectors::new()) }

fn unfinished(device: &Device) -> Vec<Extent> { device.superblock().unfinished_copies(device).unwrap() }

#[test]
fn a_mount_frees_the_blocks_of_unfinished_copies() {
    let mut device = crashed();
    device.recover();
    checked(&device);
    let copies = unfinished(&device);
    let blocks: u64 = copies.iter().map(|copy| u64::from(copy.blocks)).sum();
    assert!(copies.len() > 1 && blocks > 60, "{copies:?}");
    assert_eq!(deleted(&device).len(), 1);
    let free = device.free_blocks();

    let mounted = mount(&mut device);
    // The deleted file had one block of its own.
    assert_eq!(mounted.2, free + blocks + 1);
    let source = source_contents();
    for (name, changed) in [("source", None), ("first", Some(3)), ("second", Some(100))] {
        let mut expected = source.clone();
        if let Some(block) = changed { expected[block * 4096..][..4096].fill(0x55); }
        assert!(device.contents(device.named(name)) == expected, "{name}");
    }
    let writes = device.writes;
    assert_eq!(mount(&mut device), mounted);
    // The second mount only started and ended the log.
    assert!(device.writes - writes < 10);
}

/// Returns the contents that `produce-staging.c` writes to `source`.
fn source_contents() -> Vec<u8> { (0..200 * 8).flat_map(|sector| [1 + (sector % 251) as u8; SECTOR]).collect() }

#[test]
fn every_crash_state_of_this_cleanup_ends_the_same() {
    let mut device = crashed();
    let mounted = mount(&mut device);
    assert!(device.cuts.len() > 9);
    let uuid = device.superblock().filesystem_uuid;
    for cut in 0..device.cuts.len() - 1 {
        for (state, mut stopped) in device.sampled(cut).enumerate() {
            if matches!(discover(&stopped.log(), &uuid), Ok(LogState::Clean { .. })) {
                assert!(!has_leftovers(&stopped), "cut {cut}, state {state}");
            }
            assert_eq!(mount(&mut stopped), mounted, "cut {cut}, state {state}");
        }
    }
}

#[test]
fn keeps_blocks_that_have_another_owner() {
    let mut device = crashed();
    device.recover();
    let copies = unfinished(&device);
    let superblock = device.superblock();
    let agno = (copies[0].physical >> superblock.ag_block_log) as u32;
    let agf = device.read_at(device.group_block(agno, 0) + SECTOR as u64, SECTOR).unwrap();
    let root_block = device.group_block(agno, be32(&agf, 24).unwrap());
    device.patch(root_block, 4096, 52, |leaf| {
        let record = leaf[56..].chunks_mut(24).find(|record| be64(record, 8) == Ok(UNFINISHED_COPY_OWNER)).unwrap();
        // The log cannot belong to a file, so nothing else changes.
        record[8..16].copy_from_slice(&(u64::MAX - 3).to_be_bytes());
    });
    let mut journal = Journal::open(&device).unwrap();
    journal.free_unfinished_copies(&mut device).unwrap();
    assert_eq!(unfinished(&device), copies[..1]);
}
