// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::{Inode, directory::ShortDirectory};

fn file(directory: u64, name: &[u8]) -> NewFile<'_> {
    NewFile { directory, name, permissions: 0o4751, uid: 70_000, gid: 80_000, time: CTIME }
}

fn root(device: &Device) -> u64 { device.superblock().read_root(device).unwrap().number }

/// Returns the names and inodes of a directory.
fn listing(device: &Device, directory: u64) -> Vec<(Vec<u8>, u64)> {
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
    assert_eq!((journal.free_inodes(), counted(&device)), (free - 1, free - 1));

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
    assert_eq!((device.superblock().free_inodes, Journal::open(&device).unwrap().free_inodes()), (free - 1, free - 1));
}

#[test]
fn recovers_the_inode_and_its_name_or_neither() {
    let mut device = Device::clean();
    let root = root(&device);
    let (old, free) = (listing(&device, root), counted(&device));
    let number = Journal::open(&device).unwrap().create(&mut device, file(root, b"new")).unwrap();
    let new = listing(&device, root);
    for cut in 0..device.cuts.len() - 1 {
        let whole = (device.cuts[cut + 1].len() - device.cuts[cut].len()) as u32;
        // One sector that is missing or alone stands for the other mixtures, which are too many.
        for (state, mut crashed) in device.torn(cut).enumerate().filter(|(state, _)| state.count_ones() < 2 || state.count_ones() + 2 > whole) {
            let created = cut > 0 || state.count_ones() == whole;
            crashed.recover();
            assert!(listing(&crashed, root) == *if created { &new } else { &old }, "cut {cut}, state {state}");
            assert_eq!(be32(&crashed.inode_bytes(number), 16), Ok(u32::from(created)), "cut {cut}, state {state}");
            assert_eq!(counted(&crashed), free - u64::from(created), "cut {cut}, state {state}");
            let mut journal = Journal::open(&crashed).unwrap();
            assert_eq!(journal.free_inodes(), counted(&crashed));
            let next = journal.create(&mut crashed, file(root, b"next")).unwrap();
            assert_eq!(next == number, !created, "cut {cut}, state {state}");
        }
    }
}

#[test]
fn fills_an_inode_directory_and_then_refuses() {
    let mut device = Device::clean();
    device.keeps_cuts = false;
    let root = root(&device);
    let mut expected = listing(&device, root);
    let free = counted(&device);
    let mut journal = Journal::open(&device).unwrap();
    let mut created = 0;
    loop {
        let name = std::format!("f{created}").into_bytes();
        let writes = device.writes;
        match journal.create(&mut device, file(root, &name)) {
            Ok(number) => {
                assert!(expected.iter().all(|(_, inode)| *inode != number));
                expected.push((name, number));
                created += 1;
            }
            Err(error) => {
                assert_eq!((error, device.writes), (JournalError::Refused(Error::Unsupported), writes));
                break;
            }
        }
    }
    assert!(created > 10, "{created}");
    assert_eq!(listing(&device, root), expected);
    assert_eq!(counted(&device), free - created);
    journal.close(&mut device).unwrap();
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
    assert_eq!(journal.create(&mut device, file(root, b"new")), unsupported);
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
