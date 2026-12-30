// SPDX-License-Identifier: MPL-2.0

use super::*;

const ATIME: Timestamp = Timestamp { seconds: 1_700_000_000, nanoseconds: 1 };
const MTIME: Timestamp = Timestamp { seconds: -5, nanoseconds: 999_999_999 };

fn everything() -> AttributeChange {
    AttributeChange {
        permissions: Some(0o4711), uid: Some(70_000), gid: Some(u32::MAX - 1),
        atime: Some(ATIME), mtime: Some(MTIME), ctime: Some(CTIME),
    }
}

/// The bytes of an inode without its checksum, change count and LSN, which every transaction changes.
fn attributes(device: &Device, inode: u64) -> Vec<u8> {
    let mut bytes = device.inode_bytes(inode);
    bytes[100..120].fill(0);
    bytes
}

#[test]
fn changes_every_attribute_in_one_transaction() {
    let mut device = Device::clean();
    let superblock = device.superblock();
    let inode = device.marker();
    let old = superblock.read_inode(&device, inode).unwrap();
    let count = be64(&device.inode_bytes(inode), 104).unwrap();
    let mut journal = Journal::open(&device).unwrap();
    journal.set_attributes(&mut device, inode, everything()).unwrap();
    assert_eq!((device.writes, device.flushes), (3, 2));
    let new = superblock.read_inode(&device, inode).unwrap();
    assert_eq!((new.mode, new.uid, new.gid), (0o104711, 70_000, u32::MAX - 1));
    for (time, expected) in [(new.atime, ATIME), (new.mtime, MTIME), (new.ctime, CTIME), (new.birthtime, old.birthtime)] {
        assert_eq!((time.seconds, time.nanoseconds), (expected.seconds, expected.nanoseconds));
    }
    assert_eq!((new.size, new.blocks, new.links), (old.size, old.blocks, old.links));
    assert_eq!(be64(&device.inode_bytes(inode), 104).unwrap(), count + 1);
}

#[test]
fn keeps_the_attributes_that_a_change_leaves_out() {
    let whole = everything();
    for (change, fields) in [
        (AttributeChange { permissions: whole.permissions, ..Default::default() }, 2..4),
        (AttributeChange { uid: whole.uid, ..Default::default() }, 8..12),
        (AttributeChange { gid: whole.gid, ..Default::default() }, 12..16),
        (AttributeChange { atime: whole.atime, ..Default::default() }, 32..40),
        (AttributeChange { mtime: whole.mtime, ..Default::default() }, 40..48),
        (AttributeChange { ctime: whole.ctime, ..Default::default() }, 48..56),
    ] {
        let mut device = Device::clean();
        let inode = device.marker();
        let mut expected = attributes(&device, inode);
        Journal::open(&device).unwrap().set_attributes(&mut device, inode, change).unwrap();
        let mut changed = attributes(&device, inode);
        assert_ne!(changed[fields.clone()], expected[fields.clone()], "{fields:?}");
        changed[fields.clone()].fill(0);
        expected[fields.clone()].fill(0);
        assert!(changed == expected, "{fields:?}");
    }
}

#[test]
fn recovers_all_attributes_or_none() {
    let mut device = Device::clean();
    let inode = device.marker();
    let old = attributes(&device, inode);
    Journal::open(&device).unwrap().set_attributes(&mut device, inode, everything()).unwrap();
    let new = attributes(&device, inode);
    for cut in 0..device.cuts.len() - 1 {
        for (state, mut crashed) in device.torn(cut).into_iter().enumerate() {
            crashed.recover();
            let expected = if cut > 0 || state == 3 { &new } else { &old };
            assert!(attributes(&crashed, inode) == *expected, "cut {cut}, state {state}");
        }
    }
}

#[test]
fn moves_times_into_the_range_of_the_inode_format() {
    let device = Device::clean();
    let mut journal = Journal::open(&device).unwrap();
    let time = |seconds| Timestamp { seconds, nanoseconds: 7 };
    for (bigtime, first, last) in [(true, -(1 << 31), 16_299_260_424), (false, i64::from(i32::MIN), i64::from(i32::MAX))] {
        journal.bigtime = bigtime;
        for (given, seconds, nanoseconds) in [
            (i64::MIN, first, 0), (first, first, 0), (first + 1, first + 1, 7),
            (last - 1, last - 1, 7), (last, last, 0), (i64::MAX, last, 0),
        ] {
            let stored = journal.storable_time(time(given));
            assert_eq!((stored.seconds, stored.nanoseconds), (seconds, nanoseconds), "{given}");
        }
    }
}

#[test]
fn stores_the_first_and_the_last_time() {
    for seconds in [-(1 << 31), 16_299_260_424] {
        let mut device = Device::clean();
        let inode = device.marker();
        let time = Timestamp { seconds, nanoseconds: 0 };
        Journal::open(&device).unwrap()
            .set_attributes(&mut device, inode, AttributeChange { mtime: Some(time), ..Default::default() }).unwrap();
        assert_eq!(device.superblock().read_inode(&device, inode).unwrap().mtime.seconds, seconds);
    }
}
