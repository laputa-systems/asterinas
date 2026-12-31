// SPDX-License-Identifier: MPL-2.0

use super::{*, creations::{checked, file, index_blocks, listing, root, shape}, writes::{pattern, write}};

pub(super) fn name(directory: u64, name: &[u8], inode: u64) -> NameChange<'_> { NameChange { directory, name, inode, time: CTIME } }

pub(super) fn deleted(device: &Device) -> Vec<u64> { device.superblock().deleted_inodes(device).unwrap() }

pub(super) fn links(device: &Device, inode: u64) -> u32 { device.superblock().read_inode(device, inode).unwrap().links }

pub(super) fn reclaim(journal: &mut Journal, device: &mut Device, inode: u64) -> usize {
    (1..).find(|_| !journal.reclaim(device, inode).unwrap()).unwrap()
}

/// What a file takes from the volume: entries of the root directory, free inodes and free blocks.
pub(super) type Use = (Vec<(Vec<u8>, u64)>, (u64, u64), u64);

pub(super) fn in_use(device: &Device) -> Use { (listing(device, root(device)), checked(device), device.free_blocks()) }

/// Reports deleted files or blocks of unfinished copies, which Linux only frees when it recovers a log.
pub(super) fn has_leftovers(device: &Device) -> bool {
    !deleted(device).is_empty() || !device.superblock().unfinished_copies(device).unwrap().is_empty()
}

/// Recovers a device as a mount does, and checks it.
pub(super) fn mount(device: &mut Device) -> Use {
    let replay = prepare_replay(&device.superblock(), device).unwrap();
    replay.write_homes(device).unwrap();
    if has_leftovers(device) {
        let mut journal = Journal::resume(device).unwrap();
        journal.reclaim_deleted(device).unwrap();
        journal.free_unfinished_copies(device).unwrap();
        journal.close(device).unwrap();
        assert!(!has_leftovers(device));
    } else {
        replay.close_log(device).unwrap();
    }
    Journal::open(device).unwrap();
    let superblock = device.superblock();
    let found = in_use(device);
    assert_eq!((superblock.inode_count, superblock.free_inodes, superblock.free_blocks), (found.1.0, found.1.1, found.2));
    found
}

#[test]
fn frees_a_file_after_its_last_use() {
    let mut device = Device::clean();
    let root = root(&device);
    let before = in_use(&device);
    let mut journal = Journal::open(&device).unwrap();
    let number = journal.create(&mut device, file(root, b"gone")).unwrap();
    let data = pattern(20_000);
    write(&mut journal, &mut device, number, 0, &data);
    let generation = be32(&device.inode_bytes(number), 92).unwrap();

    assert_eq!(journal.reclaim(&mut device, number), Err(JournalError::Refused(Error::Unsupported)));
    assert_eq!(journal.remove(&mut device, name(root, b"gone", number)), Ok(0));
    assert_eq!((listing(&device, root), deleted(&device)), (before.0.clone(), vec![number]));
    let superblock = device.superblock();
    let inode = superblock.read_inode(&device, number).unwrap();
    // Without a name, the file has no parent either.
    assert_eq!((inode.links, inode.ctime.seconds, &inode.attr_fork[..4]), (0, CTIME.seconds, &[0, 4, 0, 0][..]));
    assert_eq!(superblock.read_file(&device, &inode, 0, data.len()).unwrap(), data);
    write(&mut journal, &mut device, number, 20_000, &data);

    assert_eq!(reclaim(&mut journal, &mut device, number), 1);
    assert_eq!((in_use(&device), deleted(&device)), (before.clone(), vec![]));
    assert_eq!((journal.superblock.free_inodes, journal.free_blocks()), (before.1.1, before.2));
    let raw = device.inode_bytes(number);
    assert_eq!((be16(&raw, 2), be32(&raw, 16), be64(&raw, 56), be32(&raw, 92)), (Ok(0), Ok(0), Ok(0), Ok(generation + 1)));
    assert_eq!((raw[5], raw[82], raw[83], be32(&raw, 96)), (2, 0, 2, Ok(u32::MAX)));
    assert_eq!(journal.create(&mut device, file(root, b"next")), Ok(number));
    journal.close(&mut device).unwrap();
}

#[test]
fn every_crash_state_has_the_file_or_nothing_of_it() {
    let mut device = Device::clean();
    let root = root(&device);
    let before = in_use(&device);
    let mut journal = Journal::open(&device).unwrap();
    let number = journal.create(&mut device, file(root, b"gone")).unwrap();
    // Two extents take two transactions.
    write(&mut journal, &mut device, number, 0, &pattern(5000));
    write(&mut journal, &mut device, number, 100_000, &pattern(5000));
    let with_file = in_use(&device);
    device.cuts = vec![device.durable.clone()];
    journal.remove(&mut device, name(root, b"gone", number)).unwrap();
    let removed = device.cuts.len() - 1;
    assert_eq!(reclaim(&mut journal, &mut device, number), 2);
    for cut in 0..device.cuts.len() - 1 {
        let sectors = device.written(cut).len();
        for (state, mut crashed) in device.sampled(cut).enumerate() {
            let is_removed = cut > 0 || state == sectors;
            crashed.recover();
            if (1..removed).contains(&cut) { assert_eq!(deleted(&crashed), [number]); }
            let found = mount(&mut crashed);
            assert!(found == *if is_removed { &before } else { &with_file }, "cut {cut}, state {state}");
        }
    }
}

#[test]
fn takes_files_off_any_place_of_a_list() {
    let mut full = Device::clean();
    full.keeps_cuts = false;
    let root = root(&full);
    let mut journal = Journal::open(&full).unwrap();
    let mut files = Vec::new();
    // Inodes with the same number modulo 64 are in the same list.
    let same = loop {
        let new = alloc::format!("{}", files.len());
        let number = journal.create(&mut full, file(root, new.as_bytes())).unwrap();
        files.push((new, number));
        let same: Vec<_> = files.iter().filter(|(_, other)| other % 64 == number % 64).cloned().collect();
        if same.len() == 3 { break same; }
    };
    full.keeps_cuts = true;
    full.cuts = vec![full.durable.clone()];
    for (new, number) in &same { journal.remove(&mut full, name(root, new.as_bytes(), *number)).unwrap(); }
    let [first, second, third] = [0, 1, 2].map(|index| same[index].1);
    assert_eq!(deleted(&full), [third, second, first]);
    journal.close(&mut full).unwrap();
    let expected = mount(&mut Device::with(full.durable.clone()));

    for order in [[first, second, third], [second, third, first], [third, first, second]] {
        let mut device = Device::with(full.durable.clone());
        let mut journal = Journal::open(&device).unwrap();
        for (index, number) in order.into_iter().enumerate() {
            assert_eq!(reclaim(&mut journal, &mut device, number), 1);
            let left: Vec<_> = [third, second, first].into_iter().filter(|number| !order[..=index].contains(number)).collect();
            assert_eq!(deleted(&device), left);
        }
        assert!(in_use(&device) == expected);
        for cut in 0..device.cuts.len() - 1 {
            for (state, mut crashed) in device.sampled(cut).enumerate() {
                assert!(mount(&mut crashed) == expected, "{order:?}, cut {cut}, state {state}");
            }
        }
    }
    // The states while the list grows.
    for cut in 0..full.cuts.len() - 1 {
        for mut crashed in full.sampled(cut) {
            let found = mount(&mut crashed);
            let kept = same.iter().filter(|(_, number)| found.0.iter().any(|(_, other)| other == number)).count() as u64;
            assert_eq!((found.0.len(), found.1.1), (expected.0.len() + kept as usize, expected.1.1 - kept), "cut {cut}");
        }
    }
}

#[test]
fn removes_only_empty_directories() {
    let mut device = Device::clean();
    let root = root(&device);
    let before = in_use(&device);
    let old_links = links(&device, root);
    let mut journal = Journal::open(&device).unwrap();
    let directory = journal.create(&mut device, NewFile { kind: NewKind::Directory, ..file(root, b"directory") }).unwrap();
    let files: Vec<_> = (0..12).map(|index| {
        let new = alloc::format!("{index}-{}", "n".repeat(30));
        let number = journal.create(&mut device, file(directory, new.as_bytes())).unwrap();
        (new, number)
    }).collect();
    assert_eq!(shape(&device, directory), (2, 1));
    let request = name(root, b"directory", directory);
    for (new, number) in &files {
        assert_eq!(journal.remove(&mut device, request), Err(JournalError::NotEmpty));
        assert_eq!(journal.remove(&mut device, name(directory, new.as_bytes(), *number)), Ok(0));
        reclaim(&mut journal, &mut device, *number);
    }
    assert_eq!((shape(&device, directory), links(&device, root)), ((1, 0), old_links + 1));

    let with_directory = in_use(&device);
    device.cuts = vec![device.durable.clone()];
    assert_eq!(journal.remove(&mut device, request), Ok(0));
    assert_eq!(links(&device, root), old_links);
    // A program can still have the directory open.
    assert_eq!(journal.create(&mut device, file(directory, b"late")), Err(JournalError::Missing));
    reclaim(&mut journal, &mut device, directory);
    assert!(in_use(&device) == before);
    for cut in 0..device.cuts.len() - 1 {
        for (state, mut crashed) in device.sampled(cut).enumerate() {
            let found = mount(&mut crashed);
            assert!(found == before || cut == 0 && found == with_directory, "cut {cut}, state {state}");
            assert_eq!(links(&crashed, root), old_links + u32::from(found != before));
        }
    }
}

#[test]
fn frees_every_kind_of_file() {
    let mut device = Device::clean();
    let root = root(&device);
    let before = in_use(&device);
    let mut journal = Journal::open(&device).unwrap();
    for (kind_name, kind, ..) in creations::KINDS {
        let number = journal.create(&mut device, NewFile { kind, ..file(root, kind_name) }).unwrap();
        assert_eq!(journal.remove(&mut device, name(root, kind_name, number)), Ok(0));
        assert_eq!(reclaim(&mut journal, &mut device, number), 1);
        assert!(in_use(&device) == before, "{kind:?}");
    }
}

#[test]
fn a_directory_shrinks_back_into_its_inode() {
    // Linux made one of the directories, which has its entries in another order.
    let mut was_one_block = false;
    for (fixture, made, count) in [("clean", None, 200), ("dirs", Some("leaf"), 0), ("dirs", Some("node"), 0)] {
        let is_large = made == Some("node");
        for from_end in if is_large { &[false][..] } else { &[false, true] } {
            let mut device = Device::with_fixture(fixture, Sectors::new());
            device.keeps_cuts = false;
            let mut journal = Journal::open(&device).unwrap();
            let root = root(&device);
            let directory = if let Some(made) = made { device.named(made) }
                else { journal.create(&mut device, NewFile { kind: NewKind::Directory, ..file(root, b"new") }).unwrap() };
            for index in 0..count { journal.create(&mut device, file(directory, alloc::format!("{index:03}{}", "n".repeat(index * 7 % 60)).as_bytes())).unwrap(); }
            let mut left = listing(&device, directory).split_off(2);
            if *from_end { left.reverse(); }
            let mut shapes = vec![shape(&device, directory)];
            let mut index_size = 0;
            assert!(shapes[0].1 > 2);
            let blocks = device.free_blocks() + shapes[0].1;
            while let Some((old, number)) = left.pop() {
                device.keeps_cuts = true;
                device.cuts = vec![device.durable.clone()];
                let before = listing(&device, directory);
                journal.remove(&mut device, name(directory, &old, number)).unwrap();
                device.keeps_cuts = false;
                let after = listing(&device, directory);
                assert!(before.iter().filter(|entry| entry.1 != number).eq(&after));
                let shape = shape(&device, directory);
                assert_eq!(device.free_blocks() + shape.1, blocks);
                if shapes.last() == Some(&shape) { continue; }
                shapes.push(shape);
                checked(&device);
                let old_index_size = core::mem::replace(&mut index_size, index_blocks(&device, directory));
                if is_large && index_size == old_index_size { continue; }
                for cut in 0..device.cuts.len() - 1 {
                    for (state, mut crashed) in device.sampled(cut).enumerate().step_by(if is_large { 8 } else { 1 }) {
                        crashed.recover();
                        let found = listing(&crashed, directory);
                        assert!(found == before || found == after, "{shape:?}, cut {cut}, state {state}");
                        self::shape(&crashed, directory);
                        checked(&crashed);
                    }
                }
            }
            assert_eq!(shapes.last(), Some(&(1, 0)));
            was_one_block |= shapes.contains(&(2, 1));
            journal.reclaim_deleted(&mut device).unwrap();
            assert_eq!(deleted(&device), []);
            checked(&device);
        }
    }
    assert!(was_one_block);
}

#[test]
fn removes_files_with_more_extents_than_one_transaction_can_free() {
    let mut device = Device::clean();
    device.keeps_cuts = false;
    let root = root(&device);
    let mut journal = Journal::open(&device).unwrap();
    let names = [&b"first"[..], b"second", b"third"];
    let files = names.map(|name| journal.create(&mut device, file(root, name)).unwrap());
    let extents = 500;
    // The files take turns, so no extent has more than one block.
    for index in 0..extents {
        for number in files { write(&mut journal, &mut device, number, index * 8192, b"x"); }
    }
    for (file, number) in names.into_iter().zip(files) {
        assert_eq!(journal.remove(&mut device, name(root, file, number)), Ok(0));
        assert_eq!(reclaim(&mut journal, &mut device, number) as u64, extents);
    }
    checked(&device);
}

#[test]
fn a_deleted_file_that_cannot_be_freed_does_not_stop_recovery() {
    let mut device = Device::clean();
    let root = root(&device);
    let mut journal = Journal::open(&device).unwrap();
    let number = journal.create(&mut device, file(root, b"old")).unwrap();
    journal.remove(&mut device, name(root, b"old", number)).unwrap();
    journal.close(&mut device).unwrap();
    let inode_size = usize::from(device.superblock().inode_size);
    device.patch(device.superblock().inode_offset(number).unwrap(), inode_size, 100, |inode| {
        // One block of attributes outside the inode.
        inode[64..72].copy_from_slice(&1u64.to_be_bytes());
        inode[76..80].copy_from_slice(&1u32.to_be_bytes());
        inode[83] = 2;
        let fork = 176 + usize::from(inode[82]) * 8;
        inode[fork..].fill(0);
        inode[fork + 8..fork + 16].copy_from_slice(&(20u64 << 21 | 1).to_be_bytes());
    });
    let mut journal = Journal::open(&device).unwrap();
    journal.reclaim_deleted(&mut device).unwrap();
    assert_eq!(deleted(&device), [number]);
    journal.create(&mut device, file(root, b"new")).unwrap();
    let new = listing(&device, root);
    device.recover();
    assert_eq!((listing(&device, root), deleted(&device)), (new, vec![number]));
}

#[test]
fn refuses_what_it_cannot_remove_without_writes() {
    let mut device = Device::clean();
    let root = root(&device);
    let marker = device.marker();
    let mut journal = Journal::open(&device).unwrap();
    for (directory, old, inode, error) in [
        (root, &b"other"[..], marker, JournalError::Missing), (root, b"marker", root + 1, JournalError::Missing),
        (root, b"..", root, JournalError::Refused(Error::Unsupported)), (marker, b"marker", marker, JournalError::Refused(Error::Unsupported)),
    ] {
        assert_eq!(journal.remove(&mut device, name(directory, old, inode)), Err(error), "{old:?}");
    }
    assert_eq!((device.writes, device.flushes), (0, 0));
}

#[test]
fn frees_the_file_that_a_program_had_open_when_linux_crashed() {
    let mut device = Device::with_fixture("unlinked", Sectors::new());
    device.recover();
    assert_eq!(deleted(&device).len(), 1);
    let (_, free, blocks) = in_use(&device);
    let found = mount(&mut device);
    assert_eq!(found.1, (free.0, free.1 + 1));
    assert!(found.2 >= blocks);
}
