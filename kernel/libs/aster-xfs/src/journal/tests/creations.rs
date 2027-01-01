// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::{Inode, directory::ShortDirectory, journal::extent_tree::ExtentTree, space::take_inode};

const ACCESS: [u8; 64] = [0, 0, 0, 5, 0, 0, 0, 1, 255, 255, 255, 255, 0, 7, 0, 0,
    0, 0, 0, 2, 0, 0, 3, 232, 0, 4, 0, 0, 0, 0, 0, 4, 255, 255, 255, 255, 0, 7, 0, 0,
    0, 0, 0, 16, 255, 255, 255, 255, 0, 5, 0, 0, 0, 0, 0, 32, 255, 255, 255, 255, 0, 0, 0, 0];

pub(super) fn file(directory: u64, name: &[u8]) -> NewFile<'_> {
    NewFile { directory, name, kind: NewKind::Regular, permissions: 0o4751, uid: 70_000, gid: 80_000, time: CTIME, acls: Default::default() }
}

pub(super) fn root(device: &Device) -> u64 { device.superblock().read_root(device).unwrap().number }

/// Returns the names and inodes of a directory.
pub(super) fn listing(device: &Device, directory: u64) -> Vec<(Vec<u8>, u64)> {
    let superblock = device.superblock();
    let inode = superblock.read_inode(device, directory).unwrap();
    superblock.read_dir(device, &inode).unwrap().into_iter().map(|entry| (entry.name, entry.inode)).collect()
}

/// Returns the free inodes that the allocation groups count.
fn counted(device: &Device) -> u64 {
    let superblock = device.superblock();
    let group = u64::from(superblock.ag_blocks) * u64::from(superblock.block_size);
    (0..u64::from(superblock.ag_count)).map(|agno| {
        u64::from(be32(&device.read_at(agno * group + 2 * SECTOR as u64, SECTOR).unwrap(), 28).unwrap())
    }).sum()
}

#[test]
fn creates_an_empty_file() {
    let mut device = Device::clean();
    let superblock = device.superblock();
    let root = root(&device);
    let (before, free) = (listing(&device, root), counted(&device));
    let old = superblock.read_inode(&device, root).unwrap();
    let mut journal = Journal::open(&device).unwrap();
    let number = journal.create(&mut device, file(root, b"new")).unwrap();
    assert_eq!((journal.superblock.free_inodes, counted(&device)), (free - 1, free - 1));

    let new = superblock.read_inode(&device, number).unwrap();
    assert_eq!((new.mode, new.uid, new.gid, new.links), (0o104751, 70_000, 80_000, 1));
    assert_eq!((new.size, new.blocks, new.format), (0, 0, 2));
    for time in [new.atime, new.mtime, new.ctime, new.birthtime] {
        assert_eq!((time.seconds, time.nanoseconds), (CTIME.seconds, CTIME.nanoseconds));
    }
    let raw = device.inode_bytes(number);
    let mut parent = b"\x00\x16\x01\x00\x03\x0c\x08new".to_vec();
    parent.extend(root.to_be_bytes());
    parent.extend([0; 4]);
    assert_eq!((new.attr_format, &new.attr_fork[..22], new.attr_fork.len()), (1, &parent[..], 144));
    assert_eq!((be64(&raw, 104), be64(&raw, 120), be32(&raw, 96)), (Ok(1), Ok(journal.new_flags), Ok(u32::MAX)));
    assert_eq!((be64(&raw, 152), &raw[160..176]), (Ok(number), &superblock.uuid[..]));
    assert!(superblock.extents(&device, &new).unwrap().is_empty());

    let mut expected = before;
    expected.push((b"new".to_vec(), number));
    assert_eq!(listing(&device, root), expected);
    let directory = superblock.read_inode(&device, root).unwrap();
    assert_eq!((directory.mode, directory.links, directory.atime.seconds), (old.mode, old.links, old.atime.seconds));
    assert_eq!((directory.mtime.seconds, directory.ctime.seconds), (CTIME.seconds, CTIME.seconds));

    journal.close(&mut device).unwrap();
    assert_eq!((device.superblock().free_inodes, Journal::open(&device).unwrap().superblock.free_inodes), (free - 1, free - 1));
}

#[test]
fn recovers_the_inode_and_its_name_or_neither() {
    let mut device = Device::clean();
    let root = root(&device);
    let (old, free) = (listing(&device, root), counted(&device));
    let number = Journal::open(&device).unwrap().create(&mut device, file(root, b"new")).unwrap();
    let new = listing(&device, root);
    for cut in 0..device.cuts.len() - 1 {
        let sectors = device.written(cut).len();
        for (state, mut crashed) in device.sampled(cut).enumerate() {
            // The state after the one that lacks each sector once has them all.
            let created = cut > 0 || state == sectors;
            crashed.recover();
            assert!(listing(&crashed, root) == *if created { &new } else { &old }, "cut {cut}, state {state}");
            assert_eq!(be32(&crashed.inode_bytes(number), 16), Ok(u32::from(created)), "cut {cut}, state {state}");
            assert_eq!(counted(&crashed), free - u64::from(created), "cut {cut}, state {state}");
            let mut journal = Journal::open(&crashed).unwrap();
            assert_eq!(journal.superblock.free_inodes, counted(&crashed));
            let next = journal.create(&mut crashed, file(root, b"next")).unwrap();
            assert_eq!(next == number, !created, "cut {cut}, state {state}");
        }
    }
}

#[test]
fn creation_recovers_name_mode_and_inherited_acls_together() {
    let mut device = Device::clean();
    let root = root(&device);
    let old = listing(&device, root);
    let access = ACCESS;
    let mut default = access;
    default[49] = 7;
    let request = NewFile { kind: NewKind::Directory, permissions: 0o750, acls: NewAcls { access: Some(&access), default: Some(&default) }, ..file(root, b"new") };
    let complete = |device: &Device, number| {
        let sb = device.superblock();
        let inode = sb.read_inode(device, number).unwrap();
        let attrs = sb.xattrs(device, &inode).unwrap();
        inode.mode & 0o7777 == 0o750
            && attrs.iter().any(|a| a.flags == 2 && a.name == b"SGI_ACL_FILE" && a.value == access)
            && attrs.iter().any(|a| a.flags == 2 && a.name == b"SGI_ACL_DEFAULT" && a.value == default)
    };
    let mut legacy = Device::clean();
    let legacy_root = self::root(&legacy);
    let legacy_number = Journal::open(&legacy).unwrap().create(&mut legacy, NewFile {
        kind: NewKind::Directory, permissions: 0o750, ..file(legacy_root, b"legacy")
    }).unwrap();
    assert!(!complete(&legacy, legacy_number));
    let number = Journal::open(&device).unwrap().create(&mut device, request).unwrap();
    let new = listing(&device, root);
    let mut found_created = false;
    for cut in 0..device.cuts.len() - 1 {
        for (state, mut crashed) in device.sampled(cut).enumerate() {
            crashed.recover();
            let names = listing(&crashed, root);
            assert!(names == old || names == new, "cut {cut}, state {state}");
            if names == new {
                found_created = true;
                assert!(complete(&crashed, number), "cut {cut}, state {state}");
            }
        }
    }
    assert!(found_created);
}

#[test]
fn creates_special_files_with_access_acl_and_device_numbers() {
    let mut device = Device::clean();
    let root = root(&device);
    let sb = device.superblock();
    let mut journal = Journal::open(&device).unwrap();
    for (name, kind, mode, _, _, _) in KINDS.into_iter().filter(|(_, kind, ..)| !matches!(kind, NewKind::Directory | NewKind::Symlink(_)))
        .chain([(b"regular".as_slice(), NewKind::Regular, 0x8000, 0, 0, 1)]) {
        let request = NewFile { kind, permissions: 0o750, acls: NewAcls { access: Some(&ACCESS), default: None }, ..file(root, name) };
        let number = journal.create(&mut device, request).unwrap();
        let inode = sb.read_inode(&device, number).unwrap();
        assert_eq!(inode.mode, mode | 0o750, "{kind:?}");
        let attrs = sb.xattrs(&device, &inode).unwrap();
        assert!(attrs.iter().any(|a| a.flags == 2 && a.name == b"SGI_ACL_FILE" && a.value == ACCESS), "{kind:?}");
        if let NewKind::CharDevice(id) | NewKind::BlockDevice(id) = kind { assert_eq!(inode.rdev, id); }
    }
}

#[test]
fn refuses_unrepresentable_creation_before_writing() {
    let mut device = Device::clean();
    let root = root(&device);
    let old = listing(&device, root);
    let mut large = vec![0, 0, 0, 21];
    for _ in 0..21 { large.extend([0, 0, 0, 1, 255, 255, 255, 255, 0, 7, 0, 0]); }
    let request = NewFile { kind: NewKind::Directory, acls: NewAcls { access: Some(&large), default: Some(&large) }, ..file(root, b"new") };
    assert_eq!(Journal::open(&device).unwrap().create(&mut device, request), Err(JournalError::Refused(Error::Unsupported)));
    let malformed = NewFile { acls: NewAcls { access: Some(b"bad"), default: None }, ..file(root, b"new") };
    assert_eq!(Journal::open(&device).unwrap().create(&mut device, malformed), Err(JournalError::Refused(Error::Corrupt)));
    let invalid_kind = NewFile { acls: NewAcls { access: None, default: Some(&ACCESS) }, ..file(root, b"new") };
    assert_eq!(Journal::open(&device).unwrap().create(&mut device, invalid_kind), Err(JournalError::Refused(Error::Unsupported)));
    assert_eq!((device.writes, device.flushes), (0, 0));
    assert_eq!(listing(&device, root), old);
}

#[test]
fn refuses_what_it_cannot_create_without_writes() {
    let mut device = Device::clean();
    let root = root(&device);
    let marker = device.marker();
    let mut journal = Journal::open(&device).unwrap();
    for name in [&b"marker"[..], b".", b".."] {
        assert_eq!(journal.create(&mut device, file(root, name)), Err(JournalError::Exists));
    }
    let unsupported = Err(JournalError::Refused(Error::Unsupported));
    assert_eq!(journal.create(&mut device, file(marker, b"new")), unsupported);
    assert_eq!(journal.create(&mut device, NewFile { permissions: 0o10_000, ..file(root, b"new") }), unsupported);
    journal.creates_inodes = false;
    assert_eq!(journal.create(&mut device, file(root, b"new")), unsupported);
    journal.creates_inodes = true;
    let free = core::mem::take(&mut journal.superblock.free_inodes);
    assert_eq!(journal.create(&mut device, file(root, b"new")), Err(JournalError::Refused(Error::Corrupt)));
    journal.superblock.free_inodes = free;
    assert_eq!((device.writes, device.flushes), (0, 0));

    // A free inode that is still in use must not be taken.
    let number = journal.create(&mut device, file(root, b"first")).unwrap();
    let next = device.superblock().inode_offset(number + 1).unwrap();
    let mut sector: [u8; SECTOR] = device.read_at(next, SECTOR).unwrap().try_into().unwrap();
    sector[16..20].copy_from_slice(&1u32.to_be_bytes());
    let size = usize::from(device.superblock().inode_size);
    sector[100..104].fill(0);
    let sum = crc32c(0, &sector[..size]);
    sector[100..104].copy_from_slice(&sum.to_le_bytes());
    device.durable.insert(next, sector);
    assert_eq!(journal.create(&mut device, file(root, b"second")), Err(JournalError::Refused(Error::Corrupt)));
}

/// Returns a volume without free inodes.
fn full_volume() -> Device {
    let mut device = Device::clean();
    let superblock = device.superblock();
    while let Some(taken) = take_inode(&mut Space::new(&superblock, &device), 0, None).unwrap() {
        device.apply(taken.buffers);
        let offset = superblock.inode_offset(taken.number).unwrap();
        device.patch(offset, usize::from(superblock.inode_size), 100, |inode| inode[2..4].copy_from_slice(&0x81a4u16.to_be_bytes()));
    }
    device.patch(0, SECTOR, 224, |superblock| superblock[136..144].fill(0));
    device.cuts = vec![device.durable.clone()];
    device
}

/// Checks all groups and returns the volume's inodes and the free ones.
pub(super) fn checked(device: &Device) -> (u64, u64) {
    (0..device.superblock().ag_count).fold((0, 0), |(all, free), agno| {
        device.check_group(agno);
        let (group, group_free, _) = device.check_inodes(agno);
        (all + u64::from(group), free + u64::from(group_free))
    })
}

#[test]
fn adds_inodes_to_a_volume_that_has_none_left() {
    let mut device = full_volume();
    let root = root(&device);
    let (inodes, free) = checked(&device);
    assert_eq!(free, 0);
    let blocks = device.free_blocks();
    let mut journal = Journal::open(&device).unwrap();
    let first = journal.create(&mut device, file(root, b"first")).unwrap();
    // The new inodes, the log record and the home sectors, all of which are the first of their block.
    assert_eq!((first % 64, device.flushes), (0, 3));
    assert_eq!(checked(&device), (inodes + 64, 63));
    assert_eq!((device.free_blocks(), journal.free_blocks()), (blocks - 8, blocks - 8));
    let raw = device.inode_bytes(first);
    assert_eq!(be32(&raw, 92).unwrap(), be32(&device.inode_bytes(first + 1), 92).unwrap() + 1);
    assert_eq!(journal.create(&mut device, file(root, b"second")), Ok(first + 1));
    assert_eq!(device.superblock().read_inode(&device, first + 1).unwrap().uid, 70_000);
    journal.close(&mut device).unwrap();
    let superblock = device.superblock();
    assert_eq!((superblock.inode_count, superblock.free_inodes, superblock.free_blocks), (inodes + 64, 62, blocks - 8));
    assert_eq!(superblock.inode_capacity().0 - superblock.inode_capacity().1, inodes + 2);
}

#[test]
fn every_sampled_crash_state_has_the_new_inodes_or_not() {
    let mut device = full_volume();
    let root = root(&device);
    let (old, (inodes, _)) = (listing(&device, root), checked(&device));
    Journal::open(&device).unwrap().create(&mut device, file(root, b"new")).unwrap();
    let new = listing(&device, root);
    let mut committed = 0;
    for cut in 0..device.cuts.len() - 1 {
        for (state, mut crashed) in device.sampled(cut).enumerate() {
            crashed.recover();
            let created = listing(&crashed, root) == new;
            assert!(created || listing(&crashed, root) == old, "cut {cut}, state {state}");
            assert_eq!(checked(&crashed), if created { (inodes + 64, 63) } else { (inodes, 0) }, "cut {cut}, state {state}");
            let mut journal = Journal::open(&crashed).unwrap();
            journal.create(&mut crashed, file(root, b"next")).unwrap();
            committed += usize::from(created);
        }
    }
    assert!(committed > 0);
}

#[test]
fn the_inode_trees_grow_and_shrink() {
    let mut device = full_volume();
    let superblock = device.superblock();
    let mut levels = [1; 2];
    for index in 0..300 * 64 {
        let mut space = Space::new(&superblock, &device);
        let taken = take_inode(&mut space, 0, Some(7)).unwrap().unwrap();
        let update = space.into_update().unwrap();
        assert_eq!(taken.chunk.is_some(), index % 64 == 0);
        if let Some((offset, inodes)) = taken.chunk {
            for (sector, bytes) in (0..).zip(inodes.as_chunks::<SECTOR>().0) { device.durable.insert(offset + sector * SECTOR as u64, *bytes); }
        }
        device.apply(update.buffers);
        device.apply(taken.buffers);
        let offset = superblock.inode_offset(taken.number).unwrap();
        device.patch(offset, usize::from(superblock.inode_size), 100, |inode| inode[2..4].copy_from_slice(&0x81a4u16.to_be_bytes()));
        if index % 1000 == 0 {
            device.check_group(0);
            levels = device.check_inodes(0).2;
        }
    }
    device.check_group(0);
    assert_eq!((levels, device.check_inodes(0).2), ([2, 1], [2, 1]));
}

#[test]
fn refuses_inodes_beyond_the_limit_or_the_free_space() {
    let mut device = full_volume();
    let root = root(&device);
    let mut journal = Journal::open(&device).unwrap();
    let request = file(root, b"new");
    let limit = journal.superblock.max_inodes();
    assert_eq!((journal.superblock.inode_percent, limit), (25, journal.superblock.data_blocks / 4 * 8));
    let count = core::mem::replace(&mut journal.superblock.inode_count, limit - 63);
    assert_eq!(journal.create(&mut device, request), Err(JournalError::NoSpace));
    assert_eq!(journal.superblock.inode_capacity().0, limit);

    // A volume without the limit can use all its blocks but the reserved ones.
    (journal.superblock.inode_percent, journal.superblock.inode_count) = (0, count);
    assert_eq!(journal.superblock.max_inodes(), u64::MAX);
    let superblock = device.superblock();
    let owner = device.marker();
    let mut filled = 0;
    while let Some(taken) = {
        let mut space = Space::new(&superblock, &device);
        let request = Request { inode: owner, logical: filled * 5000, blocks: 4096, unwritten: false, goal: None };
        space.allocate(&request).unwrap().map(|_| space.into_update().unwrap().buffers)
    } {
        device.apply(taken);
        filled += 1;
    }
    assert_eq!(journal.create(&mut device, request), Err(JournalError::NoSpace));
    assert_eq!((device.writes, device.flushes), (0, 0));
}

/// Returns a directory inode that has a one-letter name at each of these positions.
fn short_directory(device: &Device, positions: &[u16]) -> Inode {
    let mut inode = device.superblock().read_root(device).unwrap();
    let mut image = vec![positions.len() as u8, 0];
    image.extend(128u32.to_be_bytes());
    for (index, position) in positions.iter().enumerate() {
        image.push(1);
        image.extend(position.to_be_bytes());
        image.extend([b'a' + index as u8, 1]);
        image.extend(131u32.to_be_bytes());
    }
    inode.size = image.len() as u64;
    inode.data_fork = image;
    inode
}

#[test]
fn gives_a_name_the_position_that_linux_does() {
    let device = Device::clean();
    for (positions, index, expected) in [
        (&[][..], 0, Ok(96)), (&[96], 1, Ok(112)),
        // A hole stays free as long as the end of the block has room.
        (&[96, 4016], 2, Ok(4032)), (&[96, 4024], 1, Ok(112)), (&[4032], 0, Ok(96)),
        // The hash entries of the names need the end of the block.
        (&[96, 4032], 1, Ok(112)), (&[96, 4040], 0, Err(Error::Unsupported)),
    ] {
        let mut directory = ShortDirectory::read(&short_directory(&device, positions)).unwrap();
        let result = directory.insert(b"x", 132, 1, 4096).map(|()| {
            let image = directory.encode().unwrap();
            assert_eq!((usize::from(image[0]), image.len()), (positions.len() + 1, 6 + 9 * (positions.len() + 1)));
            let entry = &image[6 + 9 * index..][..9];
            assert_eq!((entry[3], &entry[5..]), (b'x', &132u32.to_be_bytes()[..]), "{positions:?}");
            u16::from_be_bytes([entry[1], entry[2]])
        });
        assert_eq!(result, expected, "{positions:?}");
    }
}

#[test]
fn widens_the_entries_for_a_large_inode_number() {
    let device = Device::clean();
    let mut inode = short_directory(&device, &[96]);
    let mut directory = ShortDirectory::read(&inode).unwrap();
    directory.insert(b"wide", 1 << 32, 1, 4096).unwrap();
    inode.data_fork = directory.encode().unwrap();
    inode.size = inode.data_fork.len() as u64;
    assert_eq!((&inode.data_fork[..2], inode.size), (&[2, 1][..], 10 + 13 + 16));
    let entries = device.superblock().read_dir(&device, &inode).unwrap();
    let found: Vec<_> = entries.iter().map(|entry| (&entry.name[..], entry.inode, entry.offset * 8)).collect();
    assert_eq!(found, [(&b"."[..], inode.number, 64), (b"..", 128, 80), (b"a", 131, 96), (b"wide", 1 << 32, 112)]);
}

/// Returns the format of a directory and the number of its blocks, after a check of them.
pub(super) fn shape(device: &Device, directory: u64) -> (u8, u64) {
    let superblock = device.superblock();
    let inode = superblock.read_inode(device, directory).unwrap();
    let extents = superblock.extents(device, &inode).unwrap();
    if inode.format != 1 { BlockDirectory::read(&superblock, device, &inode, &extents).unwrap(); }
    let attributes = if inode.attr_format == 1 { 0 } else { u64::from(inode.attr_nextents) };
    let blocks = inode.blocks - attributes;
    let tree = if inode.format == 3 { ExtentTree::read(&superblock, device, &inode).unwrap().1.blocks().count() } else { 0 };
    assert_eq!(blocks, extents.iter().map(|extent| u64::from(extent.blocks)).sum::<u64>() + tree as u64);
    (inode.format, blocks)
}

/// Returns the number of blocks that a directory uses for its index.
pub(super) fn index_blocks(device: &Device, directory: u64) -> usize {
    let superblock = device.superblock();
    let extents = superblock.extents(device, &superblock.read_inode(device, directory).unwrap()).unwrap();
    extents.iter().filter(|extent| extent.logical >= 1 << 23).map(|extent| extent.blocks as usize).sum()
}

#[test]
fn a_directory_grows_from_its_inode_to_blocks_with_a_tree() {
    let mut device = Device::clean();
    let root = root(&device);
    let mut journal = Journal::open(&device).unwrap();
    let mut expected = listing(&device, root);
    expected.sort();
    let mut shapes = vec![shape(&device, root)];
    let mut index_sizes = vec![0];
    for index in 0..1300 {
        let name = alloc::format!("{index:03}{}", "n".repeat(index * 7 % 60));
        let before = listing(&device, root);
        device.cuts = vec![device.durable.clone()];
        let number = journal.create(&mut device, file(root, name.as_bytes())).unwrap();
        assert!(expected.iter().all(|(_, inode)| *inode != number));
        expected.push((name.into_bytes(), number));
        let shape = shape(&device, root);
        if shapes.last() == Some(&shape) { continue; }
        shapes.push(shape);
        checked(&device);
        let index_size = index_blocks(&device, root);
        if shapes.len() > 4 && index_sizes.last() == Some(&index_size) { continue; }
        index_sizes.push(index_size);
        let new = listing(&device, root);
        for cut in 0..device.cuts.len() - 1 {
            for (state, mut crashed) in device.sampled(cut).enumerate() {
                crashed.recover();
                let found = listing(&crashed, root);
                assert!(found == before || found == new, "{shape:?}, cut {cut}, state {state}");
                self::shape(&crashed, root);
                checked(&crashed);
            }
        }
    }
    let mut found = listing(&device, root);
    expected.sort();
    found.sort();
    assert_eq!(found, expected);
    assert_eq!(shapes[..3], [(1, 0), (2, 1), (2, 2)]);
    assert!(shapes.is_sorted());
    // One block, a tree of a leaf and the free index, and a tree with nodes.
    assert_eq!(index_sizes, [0, 0, 1, 1, 2, 4, 5, 6]);
    assert_eq!(journal.create(&mut device, file(root, b"000")), Err(JournalError::Exists));
}

#[test]
fn adds_entries_to_directories_that_linux_made() {
    let mut device = Device::with_fixture("dirs", Sectors::new());
    let mut journal = Journal::open(&device).unwrap();
    for (name, grown) in [("shortform", (1, 0)), ("block", (2, 1)), ("leaf", (2, 7)), ("node", (3, 86))] {
        let directory = device.named(name);
        let mut expected = listing(&device, directory);
        for new in ["new", "another"] {
            let number = journal.create(&mut device, file(directory, new.as_bytes())).unwrap();
            expected.push((new.as_bytes().to_vec(), number));
        }
        let mut found = listing(&device, directory);
        expected.sort();
        found.sort();
        assert!(found == expected, "{name}");
        assert_eq!(shape(&device, directory), grown, "{name}");
    }
}

/// Files of each kind: name, kind, type bits of the mode, size, blocks and links.
pub(super) const KINDS: [(&[u8], NewKind<'_>, u16, usize, u64, u32); 9] = [
    (b"directory", NewKind::Directory, 0x4000, 6, 0, 2),
    (b"short link", NewKind::Symlink(b"../target"), 0xa000, 9, 0, 1),
    (b"filling link", NewKind::Symlink(&[b'f'; 192]), 0xa000, 192, 0, 1),
    (b"long link", NewKind::Symlink(&[b'l'; 193]), 0xa000, 193, 1, 1),
    (b"longest link", NewKind::Symlink(&[b'm'; 1024]), 0xa000, 1024, 1, 1),
    (b"fifo", NewKind::Fifo, 0x1000, 0, 0, 1),
    (b"socket", NewKind::Socket, 0xc000, 0, 0, 1),
    (b"character", NewKind::CharDevice(5 << 18 | 1), 0x2000, 0, 0, 1),
    (b"block", NewKind::BlockDevice(259 << 18 | 0x3_ffff), 0x6000, 0, 0, 1),
];

#[test]
fn creates_every_kind_of_file() {
    let mut device = Device::clean();
    let root = root(&device);
    let superblock = device.superblock();
    let links = superblock.read_inode(&device, root).unwrap().links;
    let before = listing(&device, root).len();
    let mut journal = Journal::open(&device).unwrap();
    for (name, kind, mode, size, blocks, links) in KINDS {
        let number = journal.create(&mut device, NewFile { kind, ..file(root, name) }).unwrap();
        let inode = superblock.read_inode(&device, number).unwrap();
        assert_eq!((inode.mode, inode.size, inode.blocks, inode.links), (mode | 0o4751, size as u64, blocks, links));
        // Tools check that a device number has 8 bytes, whatever else has room.
        assert_eq!(device.inode_bytes(number)[82], if inode.format == 0 { 1 } else { 24 });
        match kind {
            NewKind::Directory => assert_eq!(listing(&device, number), [(b".".to_vec(), number), (b"..".to_vec(), root)]),
            NewKind::Symlink(target) => assert_eq!(superblock.read_link(&device, &inode).unwrap(), target),
            NewKind::CharDevice(device) | NewKind::BlockDevice(device) => assert_eq!(inode.rdev, device),
            _ => {}
        }
    }
    let inode = superblock.read_inode(&device, root).unwrap();
    assert_eq!(inode.links, links + 1);
    let types: Vec<_> = superblock.read_dir(&device, &inode).unwrap()[before..].iter().map(|entry| entry.file_type).collect();
    assert_eq!(types, [2, 7, 7, 7, 7, 5, 6, 3, 4]);
    checked(&device);
    for target in [&[][..], &[b'x'; 1025]] {
        let request = NewFile { kind: NewKind::Symlink(target), ..file(root, b"refused") };
        assert_eq!(journal.create(&mut device, request), Err(JournalError::Refused(Error::Unsupported)));
    }
    // A new directory can hold files of its own.
    let directory = device.named("directory");
    let child = journal.create(&mut device, file(directory, b"child")).unwrap();
    assert_eq!(listing(&device, directory)[2], (b"child".to_vec(), child));
}

#[test]
fn every_crash_state_has_the_whole_file_or_nothing_of_it() {
    for (name, kind, _, size, ..) in KINDS {
        let mut device = Device::clean();
        let root = root(&device);
        let old = listing(&device, root);
        let old_links = device.superblock().read_inode(&device, root).unwrap().links;
        Journal::open(&device).unwrap().create(&mut device, NewFile { kind, ..file(root, name) }).unwrap();
        let new = listing(&device, root);
        let links = device.superblock().read_inode(&device, root).unwrap().links;
        for cut in 0..device.cuts.len() - 1 {
            for (state, mut crashed) in device.sampled(cut).enumerate() {
                crashed.recover();
                checked(&crashed);
                let superblock = crashed.superblock();
                let (found, root) = (listing(&crashed, root), superblock.read_inode(&crashed, root).unwrap());
                if found == old { assert_eq!(root.links, old_links); continue; }
                assert_eq!((&found, root.links), (&new, links), "{kind:?}, cut {cut}, state {state}");
                let inode = superblock.read_inode(&crashed, new.last().unwrap().1).unwrap();
                assert_eq!(inode.size, size as u64);
                if let NewKind::Symlink(target) = kind { assert_eq!(superblock.read_link(&crashed, &inode).unwrap(), target); }
            }
        }
    }
}
