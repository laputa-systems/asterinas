// SPDX-License-Identifier: MPL-2.0

//! Changes of files that share blocks. Linux made the fixture.

use super::{
    *, extent_trees::check_file, preallocations::{preallocate, range}, punches::punch, resizes::resize, trees::random,
    writes::{pattern, write},
};

pub(super) const BLOCK: u64 = 4096;
/// `clone` shares all blocks of `source`, `part` shares some, and `many-clone` every other block of `many`. `twice` maps
/// one block twice, as its blocks 4 and 5, and shares its blocks 6 to 9 with `donor`.
pub(super) const FILES: [&str; 9] = ["source", "clone", "part", "many", "many-clone", "wide", "wide-clone", "donor", "twice"];

fn shared() -> Device {
    let mut device = Device::with_fixture("shared", Sectors::new());
    device.keeps_cuts = false;
    device
}

/// A volume and what its files must contain.
pub(super) struct Volume {
    pub(super) device: Device,
    pub(super) journal: Journal,
    pub(super) files: Vec<(u64, Vec<u8>)>,
}

impl Volume {
    pub(super) fn new() -> Self { Self::with(shared()) }

    pub(super) fn with(device: Device) -> Self {
        let files = FILES.map(|name| device.named(name)).map(|inode| (inode, device.contents(inode))).into();
        Self { journal: Journal::open(&device).unwrap(), device, files }
    }

    pub(super) fn write(&mut self, file: usize, offset: u64, data: &[u8]) {
        let (inode, contents) = &mut self.files[file];
        write(&mut self.journal, &mut self.device, *inode, offset, data);
        let (start, end) = (offset as usize, offset as usize + data.len());
        if contents.len() < end { contents.resize(end, 0); }
        contents[start..end].copy_from_slice(data);
    }

    pub(super) fn resize(&mut self, file: usize, size: u64) -> usize {
        let (inode, contents) = &mut self.files[file];
        contents.resize(size as usize, 0);
        resize(&mut self.journal, &mut self.device, *inode, size)
    }

    pub(super) fn punch(&mut self, file: usize, offset: u64, length: u64) -> usize {
        let (inode, contents) = &mut self.files[file];
        let end = contents.len().min((offset + length) as usize);
        if (offset as usize) < end { contents[offset as usize..end].fill(0); }
        punch(&mut self.journal, &mut self.device, *inode, offset, length)
    }

    /// Makes one file share the blocks of another and returns the number of transactions.
    pub(super) fn clone(&mut self, source: usize, destination: usize) -> usize {
        let contents = self.files[source].1.clone();
        let clone = FileClone { source: self.files[source].0, destination: self.files[destination].0, permissions: 0o644, time: CTIME };
        let (inode, old) = &mut self.files[destination];
        assert_eq!(clone.destination, *inode);
        if old.len() < contents.len() { *old = contents; } else { old[..contents.len()].copy_from_slice(&contents); }
        (1..).find(|_| !self.journal.clone_file(&mut self.device, clone).unwrap()).unwrap()
    }

    /// Returns the number of blocks in the first group that count owners.
    fn tree_blocks(&self) -> u64 {
        let agf = self.device.read_at(SECTOR as u64, SECTOR).unwrap();
        u64::from(be32(&agf, 84).unwrap())
    }

    /// Checks the contents of all files and all space metadata.
    pub(super) fn check(&self) {
        for (name, (inode, contents)) in FILES.iter().zip(&self.files) {
            assert!(self.device.contents(*inode) == *contents, "{name}");
            check_file(&self.device, *inode);
        }
        assert_eq!(self.device.free_blocks(), self.journal.free_blocks());
    }
}

#[test]
fn a_write_replaces_only_the_shared_blocks_that_it_covers() {
    let mut volume = Volume::new();
    let end = volume.files[0].1.len() as u64;
    // The first block and length of the shared extents of `source`: two owners, three and two again.
    let first = volume.device.mappings(volume.files[0].0)[0].physical as u32;
    let runs = |volume: &Volume| -> Vec<_> {
        volume.device.shared_extents(0).into_iter().filter(|extent| (first..first + 64).contains(&extent.0))
            .map(|(start, blocks, owners)| (start - first, blocks, owners)).collect()
    };
    assert_eq!(runs(&volume), [(0, 16, 2), (16, 32, 3), (48, 16, 2)]);
    let steps: [(usize, u64, usize, u64, &[(u32, u32, u32)]); 6] = [
        // Within a sector of one block.
        (1, 10 * BLOCK + 700, 30, 1, &[(0, 10, 2), (11, 5, 2), (16, 32, 3), (48, 16, 2)]),
        // The same block again, which has one owner now.
        (1, 10 * BLOCK, 4096, 0, &[(0, 10, 2), (11, 5, 2), (16, 32, 3), (48, 16, 2)]),
        // From blocks with two owners into those with three.
        (1, 15 * BLOCK + 1, 2 * 4096, 3, &[(0, 10, 2), (11, 4, 2), (16, 2, 2), (18, 30, 3), (48, 16, 2)]),
        // Next to blocks with the same number of owners.
        (2, 46 * BLOCK, 2 * 4096, 2, &[(0, 10, 2), (11, 4, 2), (16, 2, 2), (18, 28, 3), (46, 18, 2)]),
        // Bytes that only the other file has after the old end stay its own.
        (0, end + 10, 3000, 2, &[(0, 10, 2), (11, 4, 2), (16, 2, 2), (18, 28, 3), (46, 17, 2)]),
        // The blocks that are still shared, without the one whose other owner went with the step before.
        (1, 0, 64 * 4096, 59, &[(16, 30, 2)]),
    ];
    for (file, offset, length, copied, expected) in steps {
        let used = |volume: &Volume| 65536 - volume.device.free_blocks() - volume.tree_blocks();
        let old = used(&volume);
        volume.write(file, offset, &pattern(length));
        volume.check();
        assert_eq!(used(&volume) - old, copied, "{file} at {offset}");
        assert_eq!(runs(&volume), expected, "{file} at {offset}");
    }
}

#[test]
fn shared_blocks_become_free_when_the_last_owner_goes() {
    let mut volume = Volume::new();
    let free = volume.device.free_blocks();
    // No block of `clone` becomes free, and two of the three transactions stop within `source`.
    assert_eq!(volume.resize(1, 0), 3);
    volume.check();
    assert_eq!(volume.device.free_blocks(), free);
    assert_eq!(volume.punch(2, 0, 64 * BLOCK), 3);
    volume.check();
    assert_eq!(volume.device.free_blocks(), free + 32);
    assert_eq!(volume.punch(0, BLOCK, 62 * BLOCK), 1);
    volume.check();
    assert_eq!(volume.device.free_blocks(), free + 32 + 62);
    // Every block of `many` is an extent with another number of owners than the next.
    volume.resize(4, 0);
    volume.resize(8, 0);
    volume.check();
    // Blocks of the extent list, and all but one of those that count owners.
    assert_eq!(volume.device.shared_extents(0).len(), 1);
    volume.resize(3, 0);
    volume.resize(5, 0);
    volume.resize(6, 100);
    volume.resize(0, 0);
    volume.check();
    assert_eq!(volume.device.shared_extents(0), []);
    volume.journal.close(&mut volume.device).unwrap();
}

#[test]
fn counts_of_owners_need_new_blocks_for_a_fragmented_extent() {
    let mut volume = Volume::new();
    let records = volume.device.shared_extents(0).len();
    for block in (1..2000).step_by(2) {
        volume.write(6, block * BLOCK, &[1]);
        if block % 100 == 1 { volume.check(); }
    }
    volume.check();
    assert_eq!(volume.device.shared_extents(0).len(), records + 999);
    // Each of these joins two records with one owner less.
    for block in (0..2000).step_by(2) {
        volume.write(6, block * BLOCK, &[2]);
        if block % 100 == 0 { volume.check(); }
    }
    volume.check();
    assert_eq!(volume.device.shared_extents(0).len(), records - 1);
}

#[test]
fn extents_are_split_where_sharing_starts_and_ends() {
    let mut volume = Volume::new();
    let parts = |volume: &Volume, limit| -> Vec<_> {
        let extents = volume.device.mappings(volume.files[0].0);
        let parts = volume.device.superblock().shared_parts(&volume.device, extents, limit).unwrap();
        parts.into_iter().map(|(extent, is_shared)| (extent.logical, extent.blocks, is_shared)).collect()
    };
    // Two and three owners are the same here.
    assert_eq!(parts(&volume, usize::MAX), [(0, 64, true)]);
    volume.write(1, 10 * BLOCK + 700, &pattern(30));
    volume.resize(1, 60 * BLOCK);
    let expected = [(0, 10, true), (10, 1, false), (11, 49, true), (60, 4, false)];
    assert_eq!(parts(&volume, usize::MAX), expected);
    for limit in 0..=4 { assert_eq!(parts(&volume, limit), expected[..limit]); }
}

#[test]
fn random_changes_of_shared_files_match_a_model() {
    let mut volume = Volume::new();
    let mut state = 0x9e37_79b9_7f4a_7c15;
    for step in 0..400 {
        let file = random(&mut state) % FILES.len();
        let size = volume.files[file].1.len().min(90 * 4096);
        let offset = random(&mut state) % (size + 5000);
        let length = random(&mut state) % (4 * 4096) + 1;
        let (offset, length) = if step % 3 == 0 { (offset, length) } else { (offset / 4096 * 4096, length.next_multiple_of(4096)) };
        match random(&mut state) % 9 {
            0..4 => volume.write(file, offset as u64, &pattern(length)),
            4 | 5 => { volume.punch(file, offset as u64, length as u64); }
            6 => {
                let source = random(&mut state) % FILES.len();
                let (from, to) = (volume.files[source].1.len(), volume.files[file].1.len());
                if source != file && (from >= to || from % 4096 == 0) { volume.clone(source, file); }
            }
            7 => { preallocate(&mut volume.journal, &mut volume.device, volume.files[file].0, offset as u64, length as u64); }
            _ => { volume.resize(file, (volume.files[file].1.len() - length.min(size / 2)) as u64); }
        }
        if step % 10 == 0 { volume.check(); }
    }
    volume.check();
    for file in 0..FILES.len() { volume.resize(file, 0); }
    volume.check();
    assert_eq!(volume.device.shared_extents(0), []);
}

#[test]
fn every_crash_state_keeps_the_other_owners_data() {
    type Change = fn(&mut Volume, u64);
    // The last two run until one of them changes the number of blocks that count owners.
    let changes: [(Change, bool); 8] = [
        // Both ends of the range are in the same block of the disk.
        (|volume, _| { volume.punch(8, 4 * BLOCK + 2048, BLOCK); }, false),
        // The block at the start of the range is also the first one to free.
        (|volume, _| { volume.punch(8, 4 * BLOCK + 2048, 5 * BLOCK + 2048); }, false),
        (|volume, _| volume.write(8, 4 * BLOCK + 2048, &pattern(4096)), false),
        (|volume, _| volume.write(1, 16 * BLOCK - 100, &pattern(200)), false),
        (|volume, _| { volume.resize(1, 20 * BLOCK); }, false),
        (|volume, _| { volume.punch(1, 4 * BLOCK + 10, 2 * BLOCK); }, false),
        (|volume, step| volume.write(6, (2 * step + 1) * BLOCK, &[1]), true),
        (|volume, step| { volume.punch(4, 2 * step * BLOCK, BLOCK); }, true),
    ];
    for (index, (change, changes_tree)) in changes.into_iter().enumerate() {
        let mut volume = Volume::new();
        let mut step = 0;
        while changes_tree {
            let (durable, blocks) = (volume.device.durable.clone(), volume.tree_blocks());
            change(&mut volume, step);
            if volume.tree_blocks() != blocks {
                let mut device = Device::with_fixture("shared", durable);
                device.recover();
                volume = Volume::with(device);
                break;
            }
            step += 1;
        }
        volume.device.keeps_cuts = true;
        volume.device.cuts = vec![volume.device.durable.clone()];
        let old = volume.files.clone();
        change(&mut volume, step);
        volume.journal.close(&mut volume.device).unwrap();
        let changed = (0..FILES.len()).find(|&file| volume.files[file] != old[file]).unwrap();
        let (mut last, mut seen) = (0, 0);
        for (state, mut crashed) in volume.device.crash_states() {
            crashed.recover();
            for (file, (inode, contents)) in old.iter().enumerate() {
                if file != changed { assert!(crashed.contents(*inode) == *contents, "change {index}, file {file}, {state}"); }
            }
            let inode = old[changed].0;
            check_file(&crashed, inode);
            let contents = crashed.contents(inode);
            let (before, after) = (&old[changed].1, &volume.files[changed].1);
            assert!([before.len(), after.len()].contains(&contents.len()), "change {index}, {state}");
            let is_known = |at: usize| [before.get(at), after.get(at)].contains(&contents.get(at));
            assert!((0..contents.len()).all(is_known), "change {index}, {state}");
            if contents == volume.files[changed].1 { last += 1; }
            if contents == old[changed].1 { seen += 1; }
            crashed.free_blocks();
        }
        assert!(last > 0 && seen > 0, "change {index}");
    }
}

#[test]
fn an_interrupted_truncate_must_end_before_a_write_to_the_blocks_it_left() {
    let mut volume = Volume::new();
    let (inode, size) = (volume.files[1].0, 4 * BLOCK + 2048);
    assert!(volume.journal.resize(&mut volume.device, FileResize { inode, size, permissions: 0o644, time: CTIME }).unwrap());
    volume.files[1].1.truncate(size as usize);
    let writes = volume.device.writes;
    let request = FileWrite { inode, offset: 5 * BLOCK, data: &[1], permissions: 0o644, time: CTIME };
    assert_eq!(volume.journal.write(&mut volume.device, request), Err(JournalError::Refused(Error::Unsupported)));
    assert_eq!(volume.device.writes, writes);
    volume.resize(1, size);
    volume.write(1, 5 * BLOCK, &[1]);
    volume.check();
}

#[test]
fn a_full_volume_refuses_to_copy_a_shared_block() {
    let mut device = shared();
    let (inode, owner) = (device.named("clone"), device.named("marker"));
    for agno in 0..device.superblock().ag_count() { device.fill_group(agno, owner, u64::from(agno) << 30); }
    let extents = device.mappings(inode);
    let mut journal = Journal::open(&device).unwrap();
    let writes = device.writes;
    let request = FileWrite { inode, offset: BLOCK, data: &[1], permissions: 0o644, time: CTIME };
    assert_eq!(journal.write(&mut device, request), Err(JournalError::NoSpace));
    assert_eq!(journal.punch(&mut device, range(inode, 100, 100)), Err(JournalError::NoSpace));
    assert_eq!((device.mappings(inode), device.writes), (extents, writes));
    // This frees no block and needs none.
    resize(&mut journal, &mut device, inode, 0);
    check_file(&device, inode);
}

#[test]
fn refuses_blocks_whose_owners_linux_stopped_to_count() {
    let mut device = shared();
    let inode = device.named("wide-clone");
    let superblock = device.superblock();
    let start = (device.mappings(inode)[0].physical & ((1 << superblock.ag_block_log) - 1)) as u32;
    let agf = device.read_at(SECTOR as u64, SECTOR).unwrap();
    let root = device.read_at(device.group_block(0, be32(&agf, 88).unwrap()), 4096).unwrap();
    for index in 0..3 {
        let leaf = device.group_block(0, be32(&root, 56 + 505 * 4 + index * 4).unwrap());
        device.patch(leaf, 4096, 52, |leaf| {
            if let Some(record) = leaf[56..].chunks_mut(12).find(|record| record[..4] == start.to_be_bytes()) { record[8..12].fill(0xff); }
        });
    }
    let mut journal = Journal::open(&device).unwrap();
    let request = FileWrite { inode, offset: 0, data: &[1], permissions: 0o644, time: CTIME };
    assert_eq!(journal.write(&mut device, request), Err(JournalError::Refused(Error::Unsupported)));
}
