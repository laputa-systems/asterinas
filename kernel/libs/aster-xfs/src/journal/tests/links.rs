// SPDX-License-Identifier: MPL-2.0

use super::{*, creations::{KINDS, checked, file, listing, root, shape}, removals::{deleted, in_use, links, mount, name, reclaim}, writes::{pattern, write}};

/// Returns the names that a file records, with their directories.
pub(super) fn parents(device: &Device, inode: u64) -> Vec<(Vec<u8>, u64)> {
    let fork = device.superblock().read_inode(device, inode).unwrap().attr_fork;
    let mut start = 4;
    let found = (0..fork[2]).map(|_| {
        let value = start + 3 + usize::from(fork[start]);
        assert_eq!((fork[start + 1], fork[start + 2]), (12, 8));
        let entry = (fork[start + 3..value].to_vec(), be64(&fork, value).unwrap());
        start = value + 12;
        entry
    }).collect();
    assert_eq!(be16(&fork, 0), Ok(start as u16));
    found
}

#[test]
fn a_file_lasts_until_its_last_name_is_gone() {
    let mut device = Device::clean();
    let root = root(&device);
    let mut journal = Journal::open(&device).unwrap();
    let other = journal.create(&mut device, NewFile { kind: NewKind::Directory, ..file(root, b"other") }).unwrap();
    let before = in_use(&device);
    for (first, kind, ..) in KINDS.into_iter().filter(|(_, kind, ..)| !matches!(kind, NewKind::Directory)).chain([(&b"file"[..], NewKind::Regular, 0, 0, 0, 0)]) {
        let number = journal.create(&mut device, NewFile { kind, ..file(root, first) }).unwrap();
        for (directory, new) in [(root, &b"second"[..]), (other, first)] { journal.link(&mut device, name(directory, new, number)).unwrap(); }
        assert_eq!((links(&device, number), listing(&device, other).last()), (3, Some(&(first.to_vec(), number))));
        assert_eq!(parents(&device, number), [(first.to_vec(), root), (b"second".to_vec(), root), (first.to_vec(), other)]);
        let types = |directory: u64| {
            let superblock = device.superblock();
            let entries = superblock.read_dir(&device, &superblock.read_inode(&device, directory).unwrap()).unwrap();
            entries.into_iter().filter(|entry| entry.inode == number).map(|entry| entry.file_type).collect::<Vec<_>>()
        };
        let [entry_type] = types(other)[..] else { panic!("{kind:?}") };
        assert_eq!(types(root), [entry_type; 2]);

        assert_eq!(journal.remove(&mut device, name(root, first, number)), Ok(2));
        assert_eq!(journal.remove(&mut device, name(other, first, number)), Ok(1));
        assert_eq!((parents(&device, number), deleted(&device)), (vec![(b"second".to_vec(), root)], vec![]));
        assert_eq!(journal.remove(&mut device, name(root, b"second", number)), Ok(0));
        assert_eq!(journal.link(&mut device, name(root, b"late", number)), Err(JournalError::Missing));
        reclaim(&mut journal, &mut device, number);
        assert!(in_use(&device) == before, "{kind:?}");
    }
}

#[test]
fn names_take_room_from_the_extents() {
    let mut device = Device::clean();
    device.keeps_cuts = false;
    let root = root(&device);
    let mut journal = Journal::open(&device).unwrap();
    let number = journal.create(&mut device, file(root, b"0")).unwrap();
    let data = pattern(3000);
    write(&mut journal, &mut device, number, 0, &data);
    let mut names = vec![(b"0".to_vec(), root)];
    let refused = loop {
        let new = alloc::format!("{}{}", names.len(), "n".repeat(20)).into_bytes();
        let writes = device.writes;
        match journal.link(&mut device, name(root, &new, number)) {
            Ok(()) => names.push((new, root)),
            Err(error) => { assert_eq!(device.writes, writes); break error; }
        }
        assert_eq!(parents(&device, number), names);
    };
    // 336 bytes for both forks, of which the extents keep 40.
    assert_eq!((refused, names.len()), (JournalError::Refused(Error::Unsupported), 1 + (336 - 40 - 4 - 16) / 36));
    assert_eq!(device.inode_bytes(number)[82], ((336 - 4 - 16 - (names.len() - 1) * 36) / 8) as u8);

    // The file can still get more extents than its inode has room for.
    for index in 1..200 { write(&mut journal, &mut device, number, index * 8192, &data); }
    let superblock = device.superblock();
    let inode = superblock.read_inode(&device, number).unwrap();
    assert_eq!((inode.format, inode.links), (3, names.len() as u32));
    for index in 0..200 { assert_eq!(superblock.read_file(&device, &inode, index * 8192, 3000).unwrap(), data); }
    let unsupported = Err(JournalError::Refused(Error::Unsupported));
    assert_eq!(journal.link(&mut device, name(root, b"more names", number)), unsupported);
    for (old, _) in &names { journal.remove(&mut device, name(root, old, number)).unwrap(); }
    reclaim(&mut journal, &mut device, number);
    checked(&device);
}

#[test]
fn every_crash_state_has_the_name_and_its_record_or_neither() {
    let mut device = Device::clean();
    let root = root(&device);
    let mut journal = Journal::open(&device).unwrap();
    let directory = journal.create(&mut device, NewFile { kind: NewKind::Directory, ..file(root, b"directory") }).unwrap();
    let number = journal.create(&mut device, file(root, b"first")).unwrap();
    for index in 0..5 { journal.create(&mut device, file(directory, alloc::format!("{index}{}", "n".repeat(20)).as_bytes())).unwrap(); }
    // The second link moves the entries of the directory to a block, which is cleared before the log record.
    for (new, expected, record) in [(&b"second"[..], (1, 0), 0), (b"a name that needs more room", (2, 1), 1)] {
        let old = (listing(&device, directory), parents(&device, number));
        device.cuts = vec![device.durable.clone()];
        journal.link(&mut device, name(directory, new, number)).unwrap();
        assert_eq!(shape(&device, directory), expected);
        let after = (listing(&device, directory), parents(&device, number));
        assert_eq!((after.0.len(), after.1.len()), (old.0.len() + 1, old.1.len() + 1));
        for cut in 0..device.cuts.len() - 1 {
            for (state, mut crashed) in device.sampled(cut).enumerate() {
                mount(&mut crashed);
                let found = (listing(&crashed, directory), parents(&crashed, number));
                assert!(found == after || cut <= record && found == old, "cut {cut}, state {state}");
                assert_eq!(links(&crashed, number), found.1.len() as u32);
            }
        }
    }
}

#[test]
fn refuses_links_without_writes() {
    let mut device = Device::clean();
    let root = root(&device);
    let marker = device.marker();
    let mut journal = Journal::open(&device).unwrap();
    for old in [&b"marker"[..], b".", b".."] { assert_eq!(journal.link(&mut device, name(root, old, marker)), Err(JournalError::Exists)); }
    let unsupported = Err(JournalError::Refused(Error::Unsupported));
    assert_eq!(journal.link(&mut device, name(marker, b"new", marker)), unsupported);
    assert_eq!(journal.link(&mut device, name(root, b"new", root)), unsupported);
    journal.creates_inodes = false;
    assert_eq!(journal.link(&mut device, name(root, b"new", marker)), unsupported);
    assert_eq!((device.writes, device.flushes), (0, 0));
}
