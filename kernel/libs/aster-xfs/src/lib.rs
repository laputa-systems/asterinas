// SPDX-License-Identifier: MPL-2.0

//! Validated access to XFS v5 metadata for read-only mounts.
//!
//! ```
//! # fn inspect(sector: &[u8]) -> Result<(), aster_xfs::Error> {
//! let superblock = aster_xfs::Superblock::decode(sector, aster_xfs::MountMode::ReadOnly)?;
//! let _block_size = superblock.block_size();
//! # Ok(())
//! # }
//! ```

#![no_std]
#![deny(unsafe_code)]

extern crate alloc;

use alloc::vec::Vec;

pub const MAGIC: u32 = 0x5846_5342;
const MAX_LOG_BYTES: u64 = 128 * 1024 * 1024;
const SUPPORTED_INCOMPAT: u32 = 0xef;

/// Failure to validate or read XFS metadata.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    Io,
    BadMagic,
    Corrupt,
    Unsupported,
    NeedsRepair,
    NeedsRecovery,
}

impl core::fmt::Display for Error {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str(match self {
            Self::Io => "xfs metadata read failed",
            Self::BadMagic => "invalid xfs magic",
            Self::Corrupt => "corrupt xfs metadata",
            Self::Unsupported => "unsupported xfs feature",
            Self::NeedsRepair => "xfs filesystem requires repair",
            Self::NeedsRecovery => "xfs log requires recovery",
        })
    }
}

impl core::error::Error for Error {}

/// Access mode used to check feature compatibility.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MountMode {
    ReadOnly,
    ReadWrite,
}

/// Reads exact byte ranges from the filesystem device.
pub trait BlockReader {
    /// Returns `None` when the requested range cannot be read in full.
    fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>>;
}

/// A validated XFS v5 superblock.
#[derive(Clone, Debug)]
pub struct Superblock {
    block_size: u32,
    sector_size: u16,
    inode_size: u16,
    inodes_per_block_log: u8,
    ag_block_log: u8,
    ag_blocks: u32,
    ag_count: u32,
    data_blocks: u64,
    free_blocks: u64,
    inode_count: u64,
    free_inodes: u64,
    root_inode: u64,
    log_start: u64,
    log_blocks: u32,
    uuid: [u8; 16],
    filesystem_uuid: [u8; 16],
}

/// An XFS timestamp in Unix time.
#[derive(Clone, Copy, Debug)]
pub struct Timestamp {
    pub seconds: i64,
    pub nanoseconds: u32,
}

/// Validated inode attributes.
#[derive(Clone, Debug)]
pub struct Inode {
    pub number: u64,
    pub mode: u16,
    pub uid: u32,
    pub gid: u32,
    pub links: u32,
    pub size: u64,
    pub blocks: u64,
    pub atime: Timestamp,
    pub mtime: Timestamp,
    pub ctime: Timestamp,
}

fn be16(data: &[u8], offset: usize) -> Result<u16, Error> {
    Ok(u16::from_be_bytes(data.get(offset..offset + 2).ok_or(Error::Corrupt)?.try_into().map_err(|_| Error::Corrupt)?))
}

fn be32(data: &[u8], offset: usize) -> Result<u32, Error> {
    Ok(u32::from_be_bytes(data.get(offset..offset + 4).ok_or(Error::Corrupt)?.try_into().map_err(|_| Error::Corrupt)?))
}

fn be64(data: &[u8], offset: usize) -> Result<u64, Error> {
    Ok(u64::from_be_bytes(data.get(offset..offset + 8).ok_or(Error::Corrupt)?.try_into().map_err(|_| Error::Corrupt)?))
}

fn checksum(data: &[u8], offset: usize) -> Result<(), Error> {
    let stored = u32::from_le_bytes(data.get(offset..offset + 4).ok_or(Error::Corrupt)?.try_into().map_err(|_| Error::Corrupt)?);
    let crc = aster_ext4::crc32c(0, data.get(..offset).ok_or(Error::Corrupt)?);
    let crc = aster_ext4::crc32c(crc, &[0; 4]);
    let crc = aster_ext4::crc32c(crc, data.get(offset + 4..).ok_or(Error::Corrupt)?);
    if crc != stored { return Err(Error::Corrupt); }
    Ok(())
}

impl Superblock {
    /// Decodes a sector and checks XFS geometry and feature compatibility.
    ///
    /// # Errors
    ///
    /// Returns an error for malformed, unsupported, or checksummed-invalid metadata.
    pub fn decode(data: &[u8], mode: MountMode) -> Result<Self, Error> {
        if data.len() < 512 { return Err(Error::Corrupt); }
        if be32(data, 0)? != MAGIC { return Err(Error::BadMagic); }
        if be16(data, 100)? & 0xf != 5 { return Err(Error::Unsupported); }
        let sector_size = be16(data, 102)?;
        if !(512..=32768).contains(&sector_size) || !sector_size.is_power_of_two() { return Err(Error::Corrupt); }
        let sector = data.get(..usize::from(sector_size)).ok_or(Error::Corrupt)?;
        checksum(sector, 224)?;
        let incompat = be32(data, 216)?;
        if incompat & !(SUPPORTED_INCOMPAT | 0x10) != 0 || be64(data, 16)? != 0
            || be64(data, 24)? != 0 || be32(data, 92)? != 0 || be64(data, 48)? == 0 || be32(data, 220)? != 0 {
            return Err(Error::Unsupported);
        }
        if incompat & 0x10 != 0 { return Err(Error::NeedsRepair); }
        if mode == MountMode::ReadWrite && be32(data, 212)? & !0xf != 0 { return Err(Error::Unsupported); }
        let block_size = be32(data, 4)?;
        let inode_size = be16(data, 104)?;
        let ag_blocks = be32(data, 84)?;
        let ag_count = be32(data, 88)?;
        let data_blocks = be64(data, 8)?;
        let inodes_per_block_log = data[123];
        let ag_block_log = data[124];
        if ag_count > 65536 { return Err(Error::Unsupported); }
        if !(1024..=65536).contains(&block_size) || !block_size.is_power_of_two()
            || u32::from(sector_size) > block_size || !(256..=2048).contains(&inode_size)
            || !inode_size.is_power_of_two() || u32::from(inode_size) > block_size
            || data[120] != block_size.trailing_zeros() as u8
            || data[121] != sector_size.trailing_zeros() as u8
            || data[122] != inode_size.trailing_zeros() as u8
            || u32::from(be16(data, 106)?) != block_size / u32::from(inode_size)
            || (1u32.checked_shl(u32::from(inodes_per_block_log)) != Some(block_size / u32::from(inode_size)))
            || ag_blocks == 0 || ag_count == 0 || ag_block_log > 31
            || (1u64 << ag_block_log) < u64::from(ag_blocks)
            || (ag_block_log > 0 && (1u64 << (ag_block_log - 1)) >= u64::from(ag_blocks))
            || data_blocks <= u64::from(ag_blocks) * u64::from(ag_count - 1)
            || data_blocks > u64::from(ag_blocks) * u64::from(ag_count)
            || data[126] != 0
        { return Err(Error::Corrupt); }
        let mut filesystem_uuid = [0; 16];
        filesystem_uuid.copy_from_slice(&data[32..48]);
        let mut uuid = filesystem_uuid;
        if incompat & 4 != 0 { uuid.copy_from_slice(&data[248..264]); }
        if uuid == [0; 16] || filesystem_uuid == [0; 16] { return Err(Error::Corrupt); }
        let sb = Self {
            block_size, sector_size, inode_size, inodes_per_block_log, ag_block_log, ag_blocks, ag_count, data_blocks,
            free_blocks: be64(data, 144)?, inode_count: be64(data, 128)?, free_inodes: be64(data, 136)?,
            root_inode: be64(data, 56)?, log_start: be64(data, 48)?, log_blocks: be32(data, 96)?, uuid, filesystem_uuid,
        };
        let log = sb.fsb_offset(sb.log_start)?;
        let bytes = u64::from(sb.log_blocks).checked_mul(u64::from(block_size)).ok_or(Error::Corrupt)?;
        let volume_bytes = data_blocks.checked_mul(u64::from(block_size)).ok_or(Error::Corrupt)?;
        let log_agblock = sb.log_start & ((1u64 << ag_block_log) - 1);
        if bytes < 1024 || log.checked_add(bytes).ok_or(Error::Corrupt)? > volume_bytes
            || log_agblock + u64::from(sb.log_blocks) > u64::from(ag_blocks)
            || sb.free_blocks > sb.data_blocks || sb.free_inodes > sb.inode_count { return Err(Error::Corrupt); }
        Ok(sb)
    }

    pub fn block_size(&self) -> u32 { self.block_size }
    pub fn sector_size(&self) -> u16 { self.sector_size }
    pub fn ag_blocks(&self) -> u32 { self.ag_blocks }
    pub fn ag_count(&self) -> u32 { self.ag_count }
    pub fn data_blocks(&self) -> u64 { self.data_blocks }
    pub fn free_blocks(&self) -> u64 { self.free_blocks }
    pub fn inode_count(&self) -> u64 { self.inode_count }
    pub fn free_inodes(&self) -> u64 { self.free_inodes }

    /// Converts an encoded filesystem block number to a byte offset.
    ///
    /// # Errors
    ///
    /// Returns an error when the block number is outside the filesystem.
    pub fn fsb_offset(&self, fsb: u64) -> Result<u64, Error> {
        let agno = fsb >> self.ag_block_log;
        let agbno = fsb & ((1u64 << self.ag_block_log) - 1);
        if agno >= u64::from(self.ag_count) || agbno >= u64::from(self.ag_blocks) { return Err(Error::Corrupt); }
        let block = agno.checked_mul(u64::from(self.ag_blocks)).and_then(|n| n.checked_add(agbno)).ok_or(Error::Corrupt)?;
        if block >= self.data_blocks { return Err(Error::Corrupt); }
        block.checked_mul(u64::from(self.block_size)).ok_or(Error::Corrupt)
    }

    /// Reads and validates the root directory inode.
    ///
    /// # Errors
    ///
    /// Returns an error on an I/O failure or invalid inode.
    pub fn read_root(&self, reader: &impl BlockReader) -> Result<Inode, Error> {
        let ino = self.root_inode;
        let ino_bits = u32::from(self.inodes_per_block_log);
        let block = ino >> ino_bits;
        let index = ino & ((1u64 << ino_bits) - 1);
        let offset = self.fsb_offset(block)?.checked_add(index * u64::from(self.inode_size)).ok_or(Error::Corrupt)?;
        let raw = reader.read_at(offset, usize::from(self.inode_size)).ok_or(Error::Io)?;
        if raw.len() != usize::from(self.inode_size) || be16(&raw, 0)? != 0x494e || raw[4] != 3
            || be64(&raw, 152)? != ino || raw.get(160..176) != Some(self.uuid.as_slice()) { return Err(Error::Corrupt); }
        checksum(&raw, 100)?;
        let mode = be16(&raw, 2)?;
        let links = be32(&raw, 16)?;
        if mode & 0xf000 != 0x4000 || links == 0 { return Err(Error::Corrupt); }
        let bigtime = be64(&raw, 120)? & 8 != 0;
        Ok(Inode {
            number: ino, mode, uid: be32(&raw, 8)?, gid: be32(&raw, 12)?, links,
            size: be64(&raw, 56)?, blocks: be64(&raw, 64)?,
            atime: timestamp(&raw, 32, bigtime)?, mtime: timestamp(&raw, 40, bigtime)?, ctime: timestamp(&raw, 48, bigtime)?,
        })
    }

    /// Validates the three allocation group header sectors.
    ///
    /// # Errors
    ///
    /// Returns an error when any header is invalid or belongs to another group.
    pub fn validate_ag(&self, agno: u32, agf: &[u8], agi: &[u8], agfl: &[u8]) -> Result<(), Error> {
        if agno >= self.ag_count { return Err(Error::Corrupt); }
        for (data, magic, seq, uuid, crc, lsn) in [(agf, 0x5841_4746, 8, 64, 216, 208), (agi, 0x5841_4749, 8, 296, 312, 320), (agfl, 0x5841_464c, 4, 8, 32, 24)] {
            if data.len() != usize::from(self.sector_size) || be32(data, 0)? != magic || be32(data, seq)? != agno || data.get(uuid..uuid + 16) != Some(self.uuid.as_slice()) { return Err(Error::Corrupt); }
            checksum(data, crc)?;
            let sequence = be64(data, lsn)?;
            if sequence != 0 && ((sequence >> 32) == 0 || (sequence as u32) >= self.log_blocks.saturating_mul(self.block_size / 512)) { return Err(Error::Corrupt); }
        }
        if be32(agf, 4)? != 1 || be32(agi, 4)? != 1 { return Err(Error::Corrupt); }
        Ok(())
    }

    /// Proves the internal log clean for the supported log shape.
    ///
    /// # Errors
    ///
    /// Returns `NeedsRecovery` when the log cannot be proven clean, or `Io` on a read failure.
    pub fn check_clean_log(&self, reader: &impl BlockReader) -> Result<(), Error> {
        let start = self.fsb_offset(self.log_start)?;
        let size = u64::from(self.log_blocks) * u64::from(self.block_size);
        if size > MAX_LOG_BYTES { return Err(Error::NeedsRecovery); }
        let first = reader.read_at(start, 1024).ok_or(Error::Io)?;
        if first.len() != 1024 || be32(&first, 0)? != 0xfeed_babe || be32(&first, 4)? != 1
            || be32(&first, 8)? != 2 || be32(&first, 12)? != 512 || be64(&first, 16)? != 1u64 << 32
            || be64(&first, 24)? != 1u64 << 32 || be32(&first, 32)? != 0
            || be32(&first, 36)? != u32::MAX || be32(&first, 40)? != 1
            || be32(&first, 300)? != 1 || first[520] != 0xaa || first[521] != 0x20
            || first.get(524..528) != Some([0x6e, 0x55, 0, 0].as_slice())
            || first.get(304..320) != Some(self.filesystem_uuid.as_slice()) { return Err(Error::NeedsRecovery); }
        let mut offset = 1024;
        while offset < size {
            let len = core::cmp::min(65536, (size - offset) as usize);
            let chunk = reader.read_at(start + offset, len).ok_or(Error::Io)?;
            if chunk.len() != len || chunk.iter().any(|byte| *byte != 0) { return Err(Error::NeedsRecovery); }
            offset += len as u64;
        }
        Ok(())
    }
}

fn timestamp(data: &[u8], offset: usize, bigtime: bool) -> Result<Timestamp, Error> {
    let (seconds, nanoseconds) = if bigtime {
        let value = be64(data, offset)?;
        ((value / 1_000_000_000) as i64 - 2_147_483_648, (value % 1_000_000_000) as u32)
    } else {
        (i64::from(be32(data, offset)? as i32), be32(data, offset + 4)?)
    };
    if nanoseconds >= 1_000_000_000 { return Err(Error::Corrupt); }
    Ok(Timestamp { seconds, nanoseconds })
}

#[cfg(test)]
mod tests {
    extern crate std;

    use std::{fs::File, io::{Read, Seek, SeekFrom}, path::PathBuf, sync::Mutex};
    use super::*;

    struct Fixture(Mutex<File>);

    struct ModifiedLog<'a> {
        image: &'a Fixture,
        offset: u64,
    }

    impl BlockReader for ModifiedLog<'_> {
        fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
            let mut bytes = self.image.read_at(offset, len)?;
            if self.offset >= offset && self.offset < offset + len as u64 {
                bytes[(self.offset - offset) as usize] = 1;
            }
            Some(bytes)
        }
    }

    impl BlockReader for Fixture {
        fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
            let mut file = self.0.lock().ok()?;
            file.seek(SeekFrom::Start(offset)).ok()?;
            let mut bytes = alloc::vec![0; len];
            file.read_exact(&mut bytes).ok()?;
            Some(bytes)
        }
    }

    fn fixture(name: &str) -> Fixture {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../target/qualification/inputs/xfs");
        Fixture(Mutex::new(File::open(root.join(std::format!("{name}.xfs"))).expect("build XFS fixtures before testing")))
    }

    fn update_checksum(data: &mut [u8], offset: usize) {
        data[offset..offset + 4].fill(0);
        let crc = aster_ext4::crc32c(0, data);
        data[offset..offset + 4].copy_from_slice(&crc.to_le_bytes());
    }

    #[test]
    fn clean_fixture_has_valid_headers_and_clean_log() {
        let image = fixture("clean");
        let sb = Superblock::decode(&image.read_at(0, 512).unwrap(), MountMode::ReadOnly).unwrap();
        for agno in 0..sb.ag_count {
            let base = u64::from(agno) * u64::from(sb.ag_blocks) * u64::from(sb.block_size);
            let sector = u64::from(sb.sector_size);
            let agf = image.read_at(base + sector, sector as usize).unwrap();
            let agi = image.read_at(base + 2 * sector, sector as usize).unwrap();
            let agfl = image.read_at(base + 3 * sector, sector as usize).unwrap();
            sb.validate_ag(agno, &agf, &agi, &agfl).unwrap();
        }
        sb.check_clean_log(&image).unwrap();
        let root = sb.read_root(&image).unwrap();
        assert_eq!(root.number, 128);
        assert_eq!(root.mode & 0xf000, 0x4000);
        assert_eq!(root.links, 3);
    }

    #[test]
    fn targeted_corruptions_are_rejected() {
        let bad_crc = fixture("bad-superblock-crc");
        assert!(matches!(Superblock::decode(&bad_crc.read_at(0, 512).unwrap(), MountMode::ReadOnly), Err(Error::Corrupt)));
        let bad_feature = fixture("unknown-incompat");
        assert!(matches!(Superblock::decode(&bad_feature.read_at(0, 512).unwrap(), MountMode::ReadOnly), Err(Error::Unsupported)));
        let bad_agf = fixture("bad-agf-magic");
        let sb = Superblock::decode(&bad_agf.read_at(0, 512).unwrap(), MountMode::ReadOnly).unwrap();
        assert_eq!(sb.validate_ag(0, &bad_agf.read_at(512, 512).unwrap(), &bad_agf.read_at(1024, 512).unwrap(), &bad_agf.read_at(1536, 512).unwrap()), Err(Error::Corrupt));
    }

    #[test]
    fn all_clean_fixtures_have_valid_geometry_and_root() {
        for name in ["clean", "multi-ag", "sparse", "fragmented", "dirs", "xattrs", "nearly-full"] {
            let image = fixture(name);
            let sb = Superblock::decode(&image.read_at(0, 512).unwrap(), MountMode::ReadOnly).unwrap();
            assert!(sb.read_root(&image).is_ok(), "{name}");
            assert!(sb.check_clean_log(&image).is_ok(), "{name}");
        }
    }

    #[test]
    fn geometry_and_feature_policy_reject_invalid_inputs() {
        let image = fixture("clean");
        let original = image.read_at(0, 512).unwrap();
        let mut invalid_geometry = original.clone();
        invalid_geometry[84..88].copy_from_slice(&0u32.to_be_bytes());
        update_checksum(&mut invalid_geometry, 224);
        assert!(matches!(Superblock::decode(&invalid_geometry, MountMode::ReadOnly), Err(Error::Corrupt)));
        let mut unknown_ro = original.clone();
        unknown_ro[212..216].copy_from_slice(&0x8000_000fu32.to_be_bytes());
        update_checksum(&mut unknown_ro, 224);
        assert!(Superblock::decode(&unknown_ro, MountMode::ReadOnly).is_ok());
        assert!(matches!(Superblock::decode(&unknown_ro, MountMode::ReadWrite), Err(Error::Unsupported)));
        let mut needs_repair = original.clone();
        needs_repair[216..220].copy_from_slice(&0xfbu32.to_be_bytes());
        update_checksum(&mut needs_repair, 224);
        assert!(matches!(Superblock::decode(&needs_repair, MountMode::ReadOnly), Err(Error::NeedsRepair)));
    }

    #[test]
    fn ag_header_identity_and_lsn_are_checked_after_checksum() {
        let image = fixture("clean");
        let sb = Superblock::decode(&image.read_at(0, 512).unwrap(), MountMode::ReadOnly).unwrap();
        let mut agf = image.read_at(512, 512).unwrap();
        let agi = image.read_at(1024, 512).unwrap();
        let agfl = image.read_at(1536, 512).unwrap();
        agf[8..12].copy_from_slice(&1u32.to_be_bytes());
        update_checksum(&mut agf, 216);
        assert_eq!(sb.validate_ag(0, &agf, &agi, &agfl), Err(Error::Corrupt));
        agf[8..12].copy_from_slice(&0u32.to_be_bytes());
        agf[208..216].copy_from_slice(&1u64.to_be_bytes());
        update_checksum(&mut agf, 216);
        assert_eq!(sb.validate_ag(0, &agf, &agi, &agfl), Err(Error::Corrupt));
    }

    #[test]
    fn later_log_record_cannot_be_mistaken_for_clean() {
        let image = fixture("clean");
        let sb = Superblock::decode(&image.read_at(0, 512).unwrap(), MountMode::ReadOnly).unwrap();
        let log = ModifiedLog { image: &image, offset: sb.fsb_offset(sb.log_start).unwrap() + 4096 };
        assert_eq!(sb.check_clean_log(&log), Err(Error::NeedsRecovery));
    }

    #[test]
    fn log_uuid_remains_the_filesystem_uuid_when_metadata_uuid_changes() {
        let image = fixture("clean");
        let mut raw = image.read_at(0, 512).unwrap();
        let features = be32(&raw, 216).unwrap() | 4;
        raw[216..220].copy_from_slice(&features.to_be_bytes());
        raw[248..264].copy_from_slice(&[1; 16]);
        update_checksum(&mut raw, 224);
        let sb = Superblock::decode(&raw, MountMode::ReadOnly).unwrap();
        assert!(sb.check_clean_log(&image).is_ok());
    }
}
