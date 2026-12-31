// SPDX-License-Identifier: MPL-2.0

//! Files that share the blocks of others.

use super::{*, extent_trees::check_file, preallocations::preallocate, shared::{BLOCK, FILES, Volume}, writes::pattern};

fn request(volume: &Volume, source: usize, destination: usize) -> FileClone {
    FileClone { source: volume.files[source].0, destination: volume.files[destination].0, permissions: 0o644, time: CTIME }
}

/// Returns the written extents of a file up to its end.
fn written(volume: &Volume, file: usize) -> Vec<Extent> {
    let blocks = volume.files[file].1.len().div_ceil(4096) as u64;
    volume.device.mappings(volume.files[file].0).into_iter().filter(|extent| !extent.unwritten && extent.logical < blocks).collect()
}

#[test]
fn a_clone_shares_all_blocks_until_a_write() {
    let mut volume = Volume::new();
    // A file that never shared blocks.
    volume.resize(7, 0);
    volume.resize(8, 0);
    volume.write(8, 0, &pattern(300_000));
    volume.write(8, 700_001, &pattern(5000));
    let inode = volume.files[8].0;
    preallocate(&mut volume.journal, &mut volume.device, inode, 100 * BLOCK, 10 * BLOCK);
    let raw = volume.device.inode_bytes(inode);
    let home = volume.device.superblock().inode_offset(inode).unwrap();
    let free = volume.device.free_blocks();
    let owners = volume.device.shared_extents(0).len();
    volume.clone(8, 7);
    volume.check();
    assert_eq!(written(&volume, 7), written(&volume, 8));
    assert_eq!(volume.device.free_blocks(), free);
    assert_eq!(volume.device.shared_extents(0).len(), owners + written(&volume, 8).len());
    // The source keeps its times.
    assert_eq!(volume.device.read_at(home, SECTOR).unwrap()[32..56], raw[32..56]);
    // The same clone again only changes the times.
    assert_eq!(volume.clone(8, 7), 1);
    assert_eq!(volume.device.free_blocks(), free);

    for file in [7, 8] {
        volume.write(file, 5 * BLOCK + 100, &[7; 100]);
        volume.check();
    }
    // Only the first write copied a block, as the second file then was its only owner.
    assert_eq!(volume.device.free_blocks(), free - 1);
    volume.resize(8, 0);
    volume.check();
    volume.resize(7, 0);
    volume.check();
    assert_eq!(volume.device.shared_extents(0).len(), owners);
}

#[test]
fn a_clone_replaces_the_old_contents_and_keeps_those_after_its_end() {
    for source in 0..FILES.len() {
        for destination in 0..FILES.len() {
            let mut volume = Volume::new();
            volume.resize(source, volume.files[source].1.len().next_multiple_of(4096) as u64);
            if source == destination { continue; }
            volume.clone(source, destination);
            volume.check();
            let end = volume.files[source].1.len() as u64 / BLOCK;
            let shared: Vec<_> = written(&volume, destination).into_iter().filter(|extent| extent.logical + u64::from(extent.blocks) <= end).collect();
            assert!(written(&volume, source).iter().all(|extent| shared.contains(extent) || extent.logical + u64::from(extent.blocks) >= end), "{source} to {destination}");
        }
    }
}

#[test]
fn every_crash_state_of_a_clone_has_old_or_new_blocks() {
    // Over nothing, over other blocks, over blocks that the files already share in part, and with holes.
    for (source, destination) in [(0, 7), (3, 8), (8, 1), (7, 8)] {
        let mut volume = Volume::new();
        if source == 0 { volume.resize(7, 0); }
        // Few extents keep the number of states small.
        if source == 3 { volume.resize(3, 6 * BLOCK); }
        if destination == 1 { volume.resize(8, 10 * BLOCK); }
        volume.device.keeps_cuts = true;
        volume.device.cuts = vec![volume.device.durable.clone()];
        let old = volume.files.clone();
        volume.clone(source, destination);
        volume.journal.close(&mut volume.device).unwrap();
        let mut complete = 0;
        for (state, mut crashed) in volume.device.crash_states() {
            crashed.recover();
            for (file, (inode, contents)) in old.iter().enumerate() {
                // The large files share no blocks with these.
                if file != destination && contents.len() < 1_000_000 { assert!(crashed.contents(*inode) == *contents, "{source} to {destination}, file {file}, {state}"); }
            }
            let inode = old[destination].0;
            check_file(&crashed, inode);
            let contents = crashed.contents(inode);
            let (before, after) = (&old[destination].1, &volume.files[destination].1);
            for (index, block) in contents.chunks(4096).enumerate() {
                let same = |known: &[u8]| known.chunks(4096).nth(index).is_some_and(|known| known.starts_with(block) || block.starts_with(known));
                assert!(same(before) || same(after), "{source} to {destination}, block {index}, {state}");
            }
            complete += usize::from(contents == *after);
            crashed.free_blocks();
        }
        assert!(complete > 0, "{source} to {destination}");
    }
}

#[test]
fn refuses_clones_that_would_change_other_contents() {
    let mut volume = Volume::new();
    let short = volume.files.iter().position(|(_, contents)| contents.len() % 4096 != 0).unwrap();
    let long = (0..FILES.len()).find(|&file| volume.files[file].1.len() > volume.files[short].1.len()).unwrap();
    let writes = volume.device.writes;
    for (source, destination) in [(short, long), (short, short)] {
        let request = request(&volume, source, destination);
        assert_eq!(volume.journal.clone_file(&mut volume.device, request), Err(JournalError::Refused(Error::Unsupported)));
    }
    assert_eq!(volume.device.writes, writes);
}
