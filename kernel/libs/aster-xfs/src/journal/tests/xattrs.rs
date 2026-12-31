// SPDX-License-Identifier: MPL-2.0

use super::{*, creations::{KINDS, checked, file, root}, removals::{in_use, mount, name, reclaim}, writes::{pattern, write}};
use crate::{Xattr, journal::xattrs::ShortAttributes, encode_posix_acl, posix_acl};

const UNSUPPORTED: Result<(), JournalError> = Err(JournalError::Refused(Error::Unsupported));

fn xattr<'a>(namespace: XattrNamespace, name: &'a [u8], value: Option<&'a [u8]>) -> XattrChange<'a> { XattrChange { namespace, name, value } }

fn user<'a>(name: &'a [u8], value: Option<&'a [u8]>) -> XattrChange<'a> { xattr(XattrNamespace::User, name, value) }

/// Returns the attributes of a file other than the records of its names.
fn xattrs(device: &Device, inode: u64) -> Vec<Xattr> {
    let superblock = device.superblock();
    let mut found = superblock.xattrs(device, &superblock.read_inode(device, inode).unwrap()).unwrap();
    found.retain(|xattr| xattr.flags & 8 == 0);
    found
}

fn names(device: &Device, inode: u64) -> Vec<Vec<u8>> {
    let superblock = device.superblock();
    let found = superblock.xattrs(device, &superblock.read_inode(device, inode).unwrap()).unwrap();
    found.into_iter().filter(|xattr| xattr.flags == 8).map(|xattr| xattr.name).collect()
}

fn stored(namespace: XattrNamespace, name: &[u8], value: &[u8]) -> Xattr {
    Xattr { flags: namespace as u8, name: name.to_vec(), value: value.to_vec() }
}

fn change(journal: &mut Journal, device: &mut Device, inode: u64, xattr: XattrChange) -> Result<(), JournalError> {
    journal.set_xattr(device, inode, AttributeChange::default(), xattr)
}

#[test]
fn files_of_all_kinds_gain_replace_and_lose_attributes() {
    let mut device = Device::clean();
    let root = root(&device);
    let mut journal = Journal::open(&device).unwrap();
    let before = in_use(&device);
    for (file_name, kind, ..) in KINDS.into_iter().chain([(&b"file"[..], NewKind::Regular, 0, 0, 0, 0)]) {
        let number = journal.create(&mut device, NewFile { kind, ..file(root, file_name) }).unwrap();
        let contents = |device: &Device| device.superblock().read_inode(device, number).map(|inode| (inode.format, inode.size, inode.rdev, inode.links)).unwrap();
        let old = contents(&device);
        // The same name in different namespaces names different attributes.
        for (namespace, value) in [(XattrNamespace::User, &b"one"[..]), (XattrNamespace::Trusted, b""), (XattrNamespace::Security, b"three")] {
            change(&mut journal, &mut device, number, xattr(namespace, b"name", Some(value))).unwrap();
        }
        change(&mut journal, &mut device, number, user(b"name", Some(b"a longer value"))).unwrap();
        assert_eq!(xattrs(&device, number), [
            stored(XattrNamespace::Trusted, b"name", b""), stored(XattrNamespace::Security, b"name", b"three"),
            stored(XattrNamespace::User, b"name", b"a longer value"),
        ]);
        assert_eq!((contents(&device), names(&device, number)), (old, vec![file_name.to_vec()]), "{kind:?}");
        for namespace in [XattrNamespace::Trusted, XattrNamespace::User, XattrNamespace::Security] {
            change(&mut journal, &mut device, number, xattr(namespace, b"name", None)).unwrap();
        }
        assert_eq!(xattrs(&device, number), []);
        checked(&device);
        journal.remove(&mut device, name(root, file_name, number)).unwrap();
        reclaim(&mut journal, &mut device, number);
        assert!(in_use(&device) == before, "{kind:?}");
    }
}

#[test]
fn a_file_without_attributes_gets_a_place_for_them() {
    let mut device = Device::clean();
    let root = root(&device);
    assert_eq!(device.inode_bytes(root)[82], 0);
    let entries = creations::listing(&device, root);
    let mut journal = Journal::open(&device).unwrap();
    let permissions = AttributeChange { permissions: Some(0o700), ..Default::default() };
    journal.set_xattr(&mut device, root, permissions, user(b"name", Some(b"value"))).unwrap();
    assert_eq!(xattrs(&device, root), [stored(XattrNamespace::User, b"name", b"value")]);
    let inode = device.superblock().read_inode(&device, root).unwrap();
    assert_eq!((inode.mode & 0o7777, creations::listing(&device, root)), (0o700, entries.clone()));
    change(&mut journal, &mut device, root, user(b"name", None)).unwrap();
    // The empty place stays.
    assert_ne!(device.inode_bytes(root)[82], 0);
    assert_eq!((xattrs(&device, root), creations::listing(&device, root)), (vec![], entries));
    checked(&device);
}

#[test]
fn attributes_fill_the_inode_and_no_more() {
    let mut device = Device::clean();
    let root = root(&device);
    let mut journal = Journal::open(&device).unwrap();
    let number = journal.create(&mut device, file(root, b"0")).unwrap();
    let data = pattern(3000);
    write(&mut journal, &mut device, number, 0, &data);
    // 336 bytes for both forks, of which the extents keep 40 and the name of the file takes 20.
    let room = 336 - 40 - 20 - 3 - 1;
    let value = pattern(room + 1);
    let writes = device.writes;
    assert_eq!(change(&mut journal, &mut device, number, user(b"n", Some(&value))), UNSUPPORTED);
    assert_eq!(device.writes, writes);
    // One byte of the length limits a value in the inode.
    change(&mut journal, &mut device, number, user(b"n", Some(&value[..room.min(255)]))).unwrap();
    let rest = room - room.min(255);
    if rest > 4 { change(&mut journal, &mut device, number, user(b"m", Some(&value[..rest - 4]))).unwrap(); }
    assert_eq!(change(&mut journal, &mut device, number, user(b"k", Some(b"does not fit any more"))), UNSUPPORTED);
    let superblock = device.superblock();
    assert_eq!(superblock.read_file(&device, &superblock.read_inode(&device, number).unwrap(), 0, 3000).unwrap(), data);
    // A replaced value makes room for the new one.
    change(&mut journal, &mut device, number, user(b"n", Some(&value[..100]))).unwrap();
    change(&mut journal, &mut device, number, user(b"k", Some(b"fits again"))).unwrap();
    checked(&device);
}

#[test]
fn every_crash_state_has_the_old_or_the_new_attributes() {
    let mut device = Device::clean();
    let root = root(&device);
    let mut journal = Journal::open(&device).unwrap();
    let fifo = journal.create(&mut device, NewFile { kind: NewKind::Fifo, ..file(root, b"fifo") }).unwrap();
    for (inode, value) in [(root, Some(&b"first"[..])), (root, Some(b"a longer value")), (root, None), (fifo, Some(b"first"))] {
        let state = |device: &Device| (xattrs(device, inode), device.superblock().read_inode(device, inode).unwrap().mode);
        let old = state(&device);
        device.cuts = vec![device.durable.clone()];
        let permissions = AttributeChange { permissions: Some(old.1 & 0o7777 ^ 0o011), ..Default::default() };
        journal.set_xattr(&mut device, inode, permissions, user(b"name", value)).unwrap();
        let new = state(&device);
        assert!(old.0 != new.0 && old.1 != new.1);
        for cut in 0..device.cuts.len() - 1 {
            for (index, mut crashed) in device.sampled(cut).enumerate() {
                mount(&mut crashed);
                let found = state(&crashed);
                assert!(found == new || cut == 0 && found == old, "cut {cut}, state {index}");
            }
        }
    }
}

#[test]
fn refuses_attributes_without_writes() {
    let mut device = Device::with_fixture("xattrs", Sectors::new());
    let superblock = device.superblock();
    let mut journal = Journal::open(&device).unwrap();
    let root = superblock.read_root(&device).unwrap();
    let external = superblock.read_dir(&device, &root).unwrap().into_iter()
        .filter(|entry| ![&b"."[..], b".."].contains(&&entry.name[..]))
        .map(|entry| entry.inode)
        .find(|inode| superblock.read_inode(&device, *inode).unwrap().attr_format != LOCAL_FORMAT).unwrap();
    assert_eq!(change(&mut journal, &mut device, external, user(b"name", Some(b"value"))), UNSUPPORTED);
    assert_eq!(change(&mut journal, &mut device, external, user(b"name", None)), UNSUPPORTED);
    for (name, value) in [(&b""[..], &b"value"[..]), (&[b'n'; 256], b"value"), (b"name", &[0; 256])] {
        assert_eq!(change(&mut journal, &mut device, root.number, user(name, Some(value))), UNSUPPORTED);
    }
    assert_eq!((device.writes, device.flushes), (0, 0));

}

#[test]
fn the_first_attribute_of_a_volume_marks_the_superblock() {
    let mut device = Device::clean();
    let has_flag = |device: &Device| device.read_at(0, SECTOR).unwrap()[101] & 0x10 != 0;
    change_superblock(&mut device, |sector| sector[101] &= !0x10).unwrap();
    device.cuts = vec![device.durable.clone()];
    assert!(!has_flag(&device));
    let root = root(&device);
    let mut journal = Journal::open(&device).unwrap();
    change(&mut journal, &mut device, root, user(b"name", Some(b"value"))).unwrap();
    for cut in 0..device.cuts.len() - 1 {
        for mut crashed in device.sampled(cut) {
            mount(&mut crashed);
            assert!(has_flag(&crashed) || xattrs(&crashed, root).is_empty());
        }
    }
    journal.close(&mut device).unwrap();
    assert!(has_flag(&device) && device.superblock().read_root(&device).is_ok());
}

#[test]
fn attributes_stay_in_the_first_sector_of_a_large_inode() {
    let device = Device::clean();
    let mut file = device.superblock().read_inode(&device, root(&device)).unwrap();
    let mut attributes = ShortAttributes::empty();
    attributes.add_parent(b"name", 128, 0).unwrap();
    // The first room is where Linux puts it, at the end of an inode of 1024 bytes.
    for (start, used, expected) in [(0, 40, Ok(37)), (0, 296, Ok(37)), (0, 297, Err(Error::Unsupported)), (100, 40, Ok(37)), (24, 40, Ok(24)), (41, 40, Ok(37))] {
        let mut raw = vec![0; 1024];
        raw[82] = start;
        (file.format, file.size) = (LOCAL_FORMAT, used);
        assert_eq!(attributes.make_room(&mut file, &mut raw).map(|()| raw[82]), expected, "{start} {used}");
    }
}

#[test]
fn access_lists_have_the_same_bytes_as_those_of_linux() {
    let device = Device::with_fixture("xattrs", Sectors::new());
    let superblock = device.superblock();
    let root = superblock.read_root(&device).unwrap();
    let mut lists = 0;
    for entry in superblock.read_dir(&device, &root).unwrap() {
        for xattr in xattrs(&device, entry.inode).into_iter().filter(|xattr| xattr.name.starts_with(b"SGI_ACL_")) {
            assert_eq!(encode_posix_acl(&posix_acl(&xattr.value).unwrap()).unwrap(), xattr.value);
            lists += 1;
        }
    }
    assert_ne!(lists, 0);
    for malformed in [&b""[..], &[1, 0, 0, 0], &[2, 0, 0, 0, 1]] { assert_eq!(encode_posix_acl(malformed), Err(Error::Corrupt)); }
}
