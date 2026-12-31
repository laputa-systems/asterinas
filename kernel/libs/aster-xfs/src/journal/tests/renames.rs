// SPDX-License-Identifier: MPL-2.0

use super::{*, creations::{KINDS, checked, file, listing, root, shape}, links::parents, trees::random, removals::{deleted, in_use, links, mount, name, reclaim}};

fn rename<'a>(from: (u64, &'a [u8]), to: (u64, &'a [u8]), inode: u64, replaced: Option<u64>) -> Rename<'a> {
    Rename { directory: from.0, name: from.1, inode, new_directory: to.0, new_name: to.1, replaced, time: CTIME }
}

fn directory(directory: u64, name: &[u8]) -> NewFile<'_> { NewFile { kind: NewKind::Directory, ..file(directory, name) } }

/// Returns the inode with this name.
fn named(device: &Device, directory: u64, name: &[u8]) -> Option<u64> {
    listing(device, directory).into_iter().find(|(found, _)| found == name).map(|(_, inode)| inode)
}

#[test]
fn moves_every_kind_of_file() {
    let mut device = Device::clean();
    let root = root(&device);
    let mut journal = Journal::open(&device).unwrap();
    let other = journal.create(&mut device, directory(root, b"other")).unwrap();
    for (first, kind, ..) in KINDS {
        let old_links = links(&device, root);
        let number = journal.create(&mut device, NewFile { kind, ..file(root, first) }).unwrap();
        let before = (listing(&device, root), listing(&device, other).len());
        let old = device.superblock().read_inode(&device, number).unwrap();
        // Within a directory, to another one, and back.
        for (from, to) in [((root, first), (root, &b"second"[..])), ((root, b"second"), (other, b"third")), ((other, b"third"), (root, first))] {
            journal.rename(&mut device, rename(from, to, number, None)).unwrap();
            assert_eq!((named(&device, from.0, from.1), named(&device, to.0, to.1)), (None, Some(number)));
            assert_eq!(parents(&device, number), [(to.1.to_vec(), to.0)]);
            let is_directory = matches!(kind, NewKind::Directory);
            assert_eq!(links(&device, root), old_links + u32::from(is_directory && to.0 == root));
            assert_eq!(links(&device, other), 2 + u32::from(is_directory && to.0 == other));
            if is_directory { assert_eq!(named(&device, number, b".."), Some(to.0)); }
            let new = device.superblock().read_inode(&device, number).unwrap();
            assert_eq!((new.mode, new.size, new.blocks, new.mtime.seconds, new.ctime.seconds), (old.mode, old.size, old.blocks, old.mtime.seconds, CTIME.seconds));
        }
        let (mut found, mut expected) = (listing(&device, root), before.0);
        found.sort();
        expected.sort();
        assert_eq!((found, listing(&device, other).len()), (expected, before.1));
    }
    checked(&device);
}

#[test]
fn every_crash_state_of_a_replacement_has_one_name() {
    for (into_other, is_directory) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut device = Device::clean();
        let root = root(&device);
        let mut journal = Journal::open(&device).unwrap();
        let other = if into_other { journal.create(&mut device, directory(root, b"other")).unwrap() } else { root };
        let kind = if is_directory { NewKind::Directory } else { NewKind::Regular };
        let number = journal.create(&mut device, NewFile { kind, ..file(root, b"old") }).unwrap();
        let replaced = journal.create(&mut device, NewFile { kind, ..file(other, b"new") }).unwrap();
        let old = (in_use(&device), listing(&device, other), links(&device, root), links(&device, other));
        device.cuts = vec![device.durable.clone()];
        journal.rename(&mut device, rename((root, b"old"), (other, b"new"), number, Some(replaced))).unwrap();
        assert_eq!((named(&device, root, b"old"), named(&device, other, b"new"), deleted(&device)), (None, Some(number), vec![replaced]));
        assert_eq!(parents(&device, number), [(b"new".to_vec(), other)]);
        // The name keeps its place in the directory.
        assert_eq!(listing(&device, other).last(), Some(&(b"new".to_vec(), number)));
        reclaim(&mut journal, &mut device, replaced);
        let new = (in_use(&device), listing(&device, other), links(&device, root), links(&device, other));
        assert_eq!((new.0.1.1, new.2 + new.3), (old.0.1.1 + 1, old.2 + old.3 - u32::from(is_directory) * if into_other { 1 } else { 2 }));
        for cut in 0..device.cuts.len() - 1 {
            for (state, mut crashed) in device.sampled(cut).enumerate() {
                let used = mount(&mut crashed);
                let found = (used, listing(&crashed, other), links(&crashed, root), links(&crashed, other));
                assert!(found == new || cut == 0 && found == old, "{into_other}, {is_directory}, cut {cut}, state {state}");
                assert_eq!(parents(&crashed, number), [if found == new { (b"new".to_vec(), other) } else { (b"old".to_vec(), root) }]);
            }
        }
    }
}

#[test]
fn a_rename_can_move_the_entries_to_and_from_a_block() {
    let mut device = Device::clean();
    let root = root(&device);
    let mut journal = Journal::open(&device).unwrap();
    let parent = journal.create(&mut device, directory(root, b"parent")).unwrap();
    let blocks = device.free_blocks();
    let long = [b'n'; 200];
    let mut number = 0;
    for index in 0..5u8 { number = journal.create(&mut device, file(parent, &[b'a' + index; 20])).unwrap(); }
    let mut old = [b'e'; 20].to_vec();
    // A name of 200 bytes does not fit in the inode, neither as an entry nor as a record.
    assert_eq!(journal.rename(&mut device, rename((parent, &old), (parent, &long[..190]), number, None)), Ok(()));
    old = long[..190].to_vec();
    assert_eq!((shape(&device, parent), device.free_blocks()), ((2, 1), blocks - 1));
    for (new, expected) in [(&b"x"[..], (1, 0)), (&long[..180], (2, 1)), (&long[..181], (2, 1)), (b"e", (1, 0))] {
        journal.rename(&mut device, rename((parent, &old), (parent, new), number, None)).unwrap();
        assert_eq!((shape(&device, parent), device.free_blocks()), (expected, blocks - expected.1));
        assert_eq!((listing(&device, parent).len(), parents(&device, number)), (7, vec![(new.to_vec(), parent)]));
        old = new.to_vec();
        checked(&device);
    }
}

#[test]
fn a_directory_can_give_up_its_block_while_another_needs_one() {
    let mut device = Device::clean();
    device.keeps_cuts = false;
    let root = root(&device);
    let mut journal = Journal::open(&device).unwrap();
    let [from, to] = [&b"from"[..], b"to"].map(|name| journal.create(&mut device, directory(root, name)).unwrap());
    let name = |index: u8| [b'a' + index; 20];
    let mut count = 0;
    let mut moved = 0;
    while shape(&device, from).1 == 0 {
        moved = journal.create(&mut device, file(from, &name(count))).unwrap();
        count += 1;
    }
    for index in 1..count { journal.create(&mut device, file(to, &name(index - 1))).unwrap(); }
    assert_eq!((shape(&device, from), shape(&device, to)), ((2, 1), (1, 0)));
    let last = name(count - 1);
    journal.rename(&mut device, rename((from, &last), (to, &last), moved, None)).unwrap();
    assert_eq!((shape(&device, from), shape(&device, to)), ((1, 0), (2, 1)));
    checked(&device);
}

#[test]
fn moves_a_directory_with_blocks() {
    for count in [20, 200] {
        let mut device = Device::clean();
        device.keeps_cuts = false;
        let root = root(&device);
        let mut journal = Journal::open(&device).unwrap();
        let [other, moved] = [&b"other"[..], b"moved"].map(|name| journal.create(&mut device, directory(root, name)).unwrap());
        for index in 0..count { journal.create(&mut device, file(moved, alloc::format!("{index:030}").as_bytes())).unwrap(); }
        let (old, old_shape) = (listing(&device, moved), shape(&device, moved));
        assert!(old_shape.1 > 0);
        journal.rename(&mut device, rename((root, b"moved"), (other, b"moved"), moved, None)).unwrap();
        let new = listing(&device, moved);
        assert_eq!((shape(&device, moved), &new[1], &new[2..]), (old_shape, &(b"..".to_vec(), other), &old[2..]));
        checked(&device);
    }
}

#[test]
fn refuses_renames_without_writes() {
    let mut device = Device::clean();
    let root = root(&device);
    let marker = device.marker();
    let mut journal = Journal::open(&device).unwrap();
    let parent = journal.create(&mut device, directory(root, b"parent")).unwrap();
    let inner = journal.create(&mut device, directory(parent, b"inner")).unwrap();
    let other = journal.create(&mut device, directory(root, b"other")).unwrap();
    let gone = journal.create(&mut device, directory(root, b"gone")).unwrap();
    journal.remove(&mut device, name(root, b"gone", gone)).unwrap();
    let writes = device.writes;
    let unsupported = JournalError::Refused(Error::Unsupported);
    for (request, error) in [
        (rename((root, b"missing"), (root, b"new"), marker, None), JournalError::Missing),
        (rename((root, b"marker"), (root, b"new"), other, None), JournalError::Missing),
        (rename((root, b"marker"), (root, b"other"), marker, None), JournalError::Exists),
        (rename((root, b"marker"), (root, b"other"), marker, Some(parent)), JournalError::Missing),
        (rename((root, b"marker"), (gone, b"new"), marker, None), JournalError::Missing),
        (rename((root, b"other"), (root, b"parent"), other, Some(parent)), JournalError::NotEmpty),
        (rename((parent, b"inner"), (root, b"parent"), inner, Some(parent)), JournalError::NotEmpty),
        (rename((root, b"other"), (root, b"marker"), other, Some(marker)), unsupported),
        (rename((root, b"marker"), (root, b"other"), marker, Some(other)), unsupported),
        (rename((root, b"parent"), (parent, b"new"), parent, None), unsupported),
        (rename((root, b"."), (root, b"new"), root, None), unsupported),
        (rename((parent, b".."), (parent, b"new"), root, None), unsupported),
        (rename((root, b"marker"), (root, b"marker"), marker, Some(marker)), unsupported),
    ] {
        assert_eq!(journal.rename(&mut device, request), Err(error), "{request:?}");
    }
    assert_eq!(device.writes, writes);
}

#[test]
fn the_directories_in_memory_are_those_on_disk() {
    let mut device = Device::with_fixture("dirs", Sectors::new());
    device.keeps_cuts = false;
    let superblock = device.superblock();
    let mut journal = Journal::open(&device).unwrap();
    let root = root(&device);
    let mut directories = ["node", "leaf", "block", "shortform"].map(|name| device.named(name)).to_vec();
    for name in [b"first", b"other"] { directories.push(journal.create(&mut device, directory(root, name)).unwrap()); }
    let mut files: Vec<_> = directories.iter().map(|directory| listing(&device, *directory).split_off(2)).collect();
    let mut state = 1;
    let mut most = 0;
    for step in 0..2000 {
        let [from, to] = [(); 2].map(|()| random(&mut state) % directories.len());
        let new = alloc::format!("{step}{}", "n".repeat(random(&mut state) % 40)).into_bytes();
        // The directories first grow and then lose most of their names.
        let grows = random(&mut state) % 8 < if step / 500 % 2 == 0 { 5 } else { 1 };
        if grows || files[from].is_empty() {
            let inode = journal.create(&mut device, file(directories[from], &new)).unwrap();
            assert_eq!(journal.create(&mut device, file(directories[to], b".")), Err(JournalError::Exists));
            files[from].push((new, inode));
        } else {
            let index = random(&mut state) % files[from].len();
            let (old, inode) = files[from].swap_remove(index);
            if step % 3 == 0 {
                journal.rename(&mut device, rename((directories[from], &old), (directories[to], &new), inode, None)).unwrap();
                files[to].push((new, inode));
            } else {
                journal.remove(&mut device, name(directories[from], &old, inode)).unwrap();
                reclaim(&mut journal, &mut device, inode);
            }
        }
        most = most.max(journal.known_directories.len());
        if step % 4 != 0 { continue; }
        for known in &journal.known_directories {
            let inode = superblock.read_inode(&device, known.inode()).unwrap();
            let read = BlockDirectory::read(&superblock, &device, &inode, &superblock.extents(&device, &inode).unwrap()).unwrap();
            assert_eq!(alloc::format!("{known:?}"), alloc::format!("{read:?}"), "step {step}");
            assert!(journal.read_dir(&device, &inode).unwrap() == superblock.read_dir(&device, &inode).unwrap());
        }
    }
    assert_eq!(most, 4);
    for (directory, mut expected) in directories.into_iter().zip(files) {
        let mut found = listing(&device, directory).split_off(2);
        expected.sort();
        found.sort();
        assert!(found == expected);
    }
    checked(&device);
}
