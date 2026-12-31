// SPDX-License-Identifier: MPL-2.0

//! Validated access to XFS v5 metadata, with journaled inode updates for
//! writable mounts.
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

mod data;
mod directory;
pub mod journal;
pub mod log;
pub mod recovery;
mod space;
mod xattr;
pub use data::{Extent, FileMapping, MAX_SYMLINK_BYTES};
pub use directory::DirEntry;
pub use xattr::{encode_posix_acl, posix_acl, Xattr};

use alloc::vec::Vec;

pub const MAGIC: u32 = 0x5846_5342;
const MAX_LOG_BYTES: u64 = 128 * 1024 * 1024;
const SUPPORTED_INCOMPAT: u32 = 0xef;

/// Computes CRC32C (Castagnoli) for XFS metadata and log records.
/// Start with zero or pass the checksum of the preceding bytes.
pub fn crc32c(seed: u32, bytes: &[u8]) -> u32 {
    let mut crc = !seed;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x82F6_3B78
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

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

/// An exclusively held device that can write metadata sectors.
///
/// All offsets are byte offsets aligned to 512 bytes. A flush that succeeds
/// makes preceding writes durable, including writes from an earlier attempt.
/// A crash before that may keep any subset of the written sectors.
///
/// Like Linux, callers assume that each sector then has its old or its new
/// contents. Virtio does not promise this. A superblock or an allocation group
/// header that a crash tears inside a sector fails its checksum, and the mount
/// is refused.
pub trait SectorDevice: BlockReader {
    /// Writes a single sector.
    ///
    /// # Errors
    /// Returns an error when the write fails. Its durability may be unknown.
    fn write_sector(&mut self, offset: u64, bytes: &[u8; 512]) -> Result<(), Error>;

    /// Writes consecutive sectors.
    ///
    /// # Errors
    /// Returns an error when a write fails. The sectors may be partly written.
    fn write_sectors(&mut self, offset: u64, bytes: &[u8]) -> Result<(), Error> {
        let (sectors, rest) = bytes.as_chunks::<512>();
        if !rest.is_empty() { return Err(Error::Io); }
        for (index, sector) in sectors.iter().enumerate() { self.write_sector(offset + index as u64 * 512, sector)?; }
        Ok(())
    }

    /// Makes preceding writes durable.
    ///
    /// # Errors
    /// Returns an error when durability could not be established.
    fn flush(&mut self) -> Result<(), Error>;
}

pub(crate) fn write_durably(device: &mut impl SectorDevice, sectors: &[(u64, [u8; 512])]) -> Result<(), Error> {
    for run in sectors.chunk_by(|(offset, _), (next, _)| offset + 512 == *next) {
        let bytes: Vec<u8> = run.iter().flat_map(|(_, bytes)| *bytes).collect();
        device.write_sectors(run[0].0, &bytes)?;
    }
    device.flush()
}

/// A validated XFS v5 superblock.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Superblock {
    block_size: u32,
    sector_size: u16,
    inode_size: u16,
    inodes_per_block_log: u8,
    inode_alignment: u32,
    sparse_inode_alignment: u32,
    reflink: bool,
    rmapbt: bool,
    counts_inode_tree_blocks: bool,
    dir_block_log: u8,
    ag_block_log: u8,
    ag_blocks: u32,
    ag_count: u32,
    data_blocks: u64,
    free_blocks: u64,
    inode_count: u64,
    free_inodes: u64,
    /// The share of the blocks that inodes can take, or 0 for no limit.
    inode_percent: u8,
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
    pub rdev: u32,
    pub atime: Timestamp,
    pub mtime: Timestamp,
    pub ctime: Timestamp,
    pub birthtime: Timestamp,
    format: u8,
    nextents: u64,
    data_fork: Vec<u8>,
    attr_format: u8,
    attr_nextents: u64,
    attr_fork: Vec<u8>,
}

impl Inode {
    /// Returns whether file data is stored inside the inode.
    pub fn is_local(&self) -> bool { self.format == 1 }

    /// Returns an inode whose data fork is this one's attribute fork, unless that is empty or stored inside the inode.
    fn attribute_fork(&self) -> Option<Self> {
        (!self.attr_fork.is_empty() && self.attr_format != 1).then(|| Self {
            format: self.attr_format, nextents: self.attr_nextents, data_fork: self.attr_fork.clone(), ..self.clone()
        })
    }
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
    let crc = crc32c(0, data.get(..offset).ok_or(Error::Corrupt)?);
    let crc = crc32c(crc, &[0; 4]);
    let crc = crc32c(crc, data.get(offset + 4..).ok_or(Error::Corrupt)?);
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
        let ro_compat = be32(data, 212)?;
        if mode == MountMode::ReadWrite && ro_compat & !0xf != 0 { return Err(Error::Unsupported); }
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
            || data[126] != 0 || data[192] > 6 || block_size.checked_shl(u32::from(data[192])).is_none_or(|size| size > 65536)
        { return Err(Error::Corrupt); }
        let mut filesystem_uuid = [0; 16];
        filesystem_uuid.copy_from_slice(&data[32..48]);
        let mut uuid = filesystem_uuid;
        if incompat & 4 != 0 { uuid.copy_from_slice(&data[248..264]); }
        if uuid == [0; 16] || filesystem_uuid == [0; 16] { return Err(Error::Corrupt); }
        let sb = Self {
            block_size, sector_size, inode_size, inodes_per_block_log, inode_alignment: be32(data, 180)?,
            sparse_inode_alignment: be32(data, 228)?, reflink: ro_compat & 4 != 0, rmapbt: ro_compat & 2 != 0, counts_inode_tree_blocks: ro_compat & 8 != 0,
            dir_block_log: data[192], ag_block_log, ag_blocks, ag_count, data_blocks,
            free_blocks: be64(data, 144)?, inode_count: be64(data, 128)?, free_inodes: be64(data, 136)?, inode_percent: data[127],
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

    fn valid_lsn(&self, lsn: u64) -> bool {
        let cycle = lsn >> 32;
        let blocks = u64::from(self.log_blocks) * u64::from(self.block_size / 512);
        cycle != 0 && cycle != u64::from(log::MAGIC) && u64::from(lsn as u32) < blocks
    }

    pub fn block_size(&self) -> u32 { self.block_size }
    pub fn sector_size(&self) -> u16 { self.sector_size }
    pub fn ag_blocks(&self) -> u32 { self.ag_blocks }
    pub fn ag_count(&self) -> u32 { self.ag_count }
    pub fn data_blocks(&self) -> u64 { self.data_blocks }
    pub fn free_blocks(&self) -> u64 { self.free_blocks }
    pub fn inode_count(&self) -> u64 { self.inode_count }
    pub fn free_inodes(&self) -> u64 { self.free_inodes }
    /// Returns whether files can share blocks.
    pub fn shares_blocks(&self) -> bool { self.reflink }

    /// Returns how many inodes the volume could have, and how many of those no file uses.
    ///
    /// Like Linux, this counts the inodes that would fit into all free blocks.
    pub fn inode_capacity(&self) -> (u64, u64) {
        let fitting = self.inode_count.saturating_add(self.free_blocks << self.inodes_per_block_log);
        let total = fitting.min(self.max_inodes()).max(self.inode_count);
        (total, total - (self.inode_count - self.free_inodes))
    }

    /// Returns how many inodes the volume can have. It can have more if the limit became lower later.
    fn max_inodes(&self) -> u64 {
        if self.inode_percent == 0 { return u64::MAX; }
        let chunk_blocks = u64::from((space::CHUNK_INODES >> self.inodes_per_block_log).max(1));
        let blocks = (u128::from(self.data_blocks) * u128::from(self.inode_percent) / 100) as u64;
        (blocks / chunk_blocks * chunk_blocks) << self.inodes_per_block_log
    }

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
        let root = self.read_inode(reader, self.root_inode)?;
        if root.mode & 0xf000 != 0x4000 || root.links == 0 { return Err(Error::Corrupt); }
        Ok(root)
    }

    /// Reads and validates an inode by its filesystem inode number.
    ///
    /// The inode can be one without links, whose file was deleted while a program had it open.
    ///
    /// # Errors
    ///
    /// Returns an error on an I/O failure or invalid inode.
    pub fn read_inode(&self, reader: &impl BlockReader, ino: u64) -> Result<Inode, Error> {
        let offset = self.inode_offset(ino)?;
        let raw = reader.read_at(offset, usize::from(self.inode_size)).ok_or(Error::Io)?;
        if raw.len() != usize::from(self.inode_size) || be16(&raw, 0)? != 0x494e || raw[4] != 3
            || be64(&raw, 152)? != ino || raw.get(160..176) != Some(self.uuid.as_slice()) { return Err(Error::Corrupt); }
        checksum(&raw, 100)?;
        let mode = be16(&raw, 2)?;
        let links = be32(&raw, 16)?;
        if !matches!(mode & 0xf000, 0x1000 | 0x2000 | 0x4000 | 0x6000 | 0x8000 | 0xa000 | 0xc000)
            || be64(&raw, 64)? > self.data_blocks { return Err(Error::Corrupt); }
        let flags2 = be64(&raw, 120)?;
        let bigtime = flags2 & 8 != 0;
        let nextents = if flags2 & 16 != 0 { be64(&raw, 24)? } else { u64::from(be32(&raw, 76)?) };
        let fork_end = if raw[82] == 0 { raw.len() } else { 176 + usize::from(raw[82]) * 8 };
        if fork_end > raw.len() || nextents > self.data_blocks { return Err(Error::Corrupt); }
        let data_fork = raw.get(176..fork_end).ok_or(Error::Corrupt)?.to_vec();
        let attr_nextents = if flags2 & 16 != 0 { u64::from(be32(&raw, 76)?) } else { u64::from(be16(&raw, 80)?) };
        let blocks = be64(&raw, 64)?;
        if attr_nextents > self.data_blocks || nextents.checked_add(attr_nextents).is_none_or(|count| count > blocks) { return Err(Error::Corrupt); }
        let attr_fork = if raw[82] == 0 { Vec::new() } else { raw[fork_end..].to_vec() };
        Ok(Inode {
            number: ino, mode, uid: be32(&raw, 8)?, gid: be32(&raw, 12)?, links,
            size: be64(&raw, 56)?, blocks,
            rdev: if raw[5] == 0 { be32(&raw, 176)? } else { 0 },
            atime: timestamp(&raw, 32, bigtime)?, mtime: timestamp(&raw, 40, bigtime)?, ctime: timestamp(&raw, 48, bigtime)?,
            birthtime: timestamp(&raw, 144, bigtime)?,
            format: raw[5], nextents, data_fork, attr_format: raw[83], attr_nextents, attr_fork,
        })
    }

    fn inode_offset(&self, ino: u64) -> Result<u64, Error> {
        let ino_bits = u32::from(self.inodes_per_block_log);
        let index = ino & ((1u64 << ino_bits) - 1);
        self.fsb_offset(ino >> ino_bits)?.checked_add(index * u64::from(self.inode_size)).ok_or(Error::Corrupt)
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
            if sequence != 0 && !self.valid_lsn(sequence) { return Err(Error::Corrupt); }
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
        if !log::is_mkfs_record(&first, &self.filesystem_uuid) { return Err(Error::NeedsRecovery); }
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

    #[test]
    fn crc32c_matches_known_vector() {
        let data = b"123456789";
        for split in 0..=data.len() {
            let crc = crc32c(0, &data[..split]);
            assert_eq!(crc32c(crc, &data[split..]), 0xE306_9283);
        }
    }

    #[test]
    fn truncated_or_corrupted_superblock_is_refused() {
        let mut bytes = fixture("clean").read_at(0, 512).unwrap();
        Superblock::decode(&bytes, MountMode::ReadOnly).unwrap();
        for i in 0..bytes.len() {
            assert!(Superblock::decode(&bytes[..i], MountMode::ReadOnly).is_err());
            bytes[i] ^= 0xff;
            assert!(Superblock::decode(&bytes, MountMode::ReadOnly).is_err());
            bytes[i] ^= 0xff;
        }
    }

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
        let crc = crc32c(0, data);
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
        assert_eq!(root.birthtime.seconds, 946684800);
    }

    #[test]
    fn arbitrary_inode_numbers_are_checked() {
        let image = fixture("clean");
        let sb = Superblock::decode(&image.read_at(0, 512).unwrap(), MountMode::ReadOnly).unwrap();
        let root = sb.read_inode(&image, sb.root_inode).unwrap();
        assert_eq!(root.number, sb.root_inode);
        assert!(sb.read_inode(&image, u64::MAX).is_err());
    }

    #[test]
    fn clean_fixture_directory_and_file_content() {
        let image = fixture("clean");
        let sb = Superblock::decode(&image.read_at(0, 512).unwrap(), MountMode::ReadOnly).unwrap();
        let root = sb.read_root(&image).unwrap();
        let entries = sb.read_dir(&image, &root).unwrap();
        let marker = entries.iter().find(|entry| entry.name == b"marker").unwrap();
        assert_eq!(marker.file_type, 1);
        let inode = sb.read_inode(&image, marker.inode).unwrap();
        assert_eq!(sb.read_file(&image, &inode, 0, 1024).unwrap(), b"xfs-clean\n");
    }

    #[test]
    fn refuses_a_directory_that_has_a_block_twice() {
        let image = fixture("dirs");
        let sb = Superblock::decode(&image.read_at(0, 512).unwrap(), MountMode::ReadOnly).unwrap();
        let root = sb.read_root(&image).unwrap();
        let number = sb.read_dir(&image, &root).unwrap().into_iter().find(|entry| entry.name == b"block").unwrap().inode;
        let mut directory = sb.read_inode(&image, number).unwrap();
        sb.read_dir(&image, &directory).unwrap();
        let first = sb.extents(&image, &directory).unwrap()[0].clone();
        let [high, low] = Extent { logical: first.logical + 1024, ..first }.encode();
        directory.data_fork[16..24].copy_from_slice(&high.to_be_bytes());
        directory.data_fork[24..32].copy_from_slice(&low.to_be_bytes());
        directory.nextents += 1;
        assert_eq!(sb.extents(&image, &directory).unwrap().len(), 2);
        assert_eq!(sb.read_dir(&image, &directory), Err(Error::Corrupt));
    }

    #[test]
    fn fixture_directory_formats_and_file_extents() {
        for name in ["clean", "multi-ag", "sparse", "fragmented", "dirs", "xattrs", "nearly-full"] {
            let image = fixture(name);
            let sb = Superblock::decode(&image.read_at(0, 512).unwrap(), MountMode::ReadOnly).unwrap();
            let root = sb.read_root(&image).unwrap();
            let children = sb.read_dir(&image, &root).unwrap();
            for child in children.iter().filter(|entry| entry.name != b"." && entry.name != b"..") {
                let inode = sb.read_inode(&image, child.inode).unwrap();
                if inode.mode & 0xf000 == 0x4000 {
                    sb.read_dir(&image, &inode).unwrap_or_else(|error| panic!("{name}: {:?}: {error:?}", child.name));
                } else if inode.mode & 0xf000 == 0x8000 {
                    sb.read_file(&image, &inode, 0, 4096).unwrap_or_else(|error| panic!("{name}: {:?}: {error:?}", child.name));
                }
            }
        }
    }

    #[test]
    fn fixture_xattr_values() {
        let image = fixture("xattrs");
        let sb = Superblock::decode(&image.read_at(0, 512).unwrap(), MountMode::ReadOnly).unwrap();
        let root = sb.read_root(&image).unwrap();
        let children = sb.read_dir(&image, &root).unwrap();
        for (file, attr, value) in [(b"shortform".as_slice(), b"small".as_slice(), b"small".as_slice()), (b"remote".as_slice(), b"large".as_slice(), &[b'R'; 16000][..])] {
            let child = children.iter().find(|entry| entry.name == file).unwrap();
            let inode = sb.read_inode(&image, child.inode).unwrap();
            let attrs = sb.xattrs(&image, &inode).unwrap();
            assert_eq!(attrs.iter().find(|entry| entry.name == attr).unwrap().value, value);
        }
        let child = children.iter().find(|entry| entry.name == b"leaf").unwrap();
        let inode = sb.read_inode(&image, child.inode).unwrap();
        assert_eq!(sb.xattrs(&image, &inode).unwrap().iter().filter(|a| a.name.starts_with(b"entry")).count(), 30);
    }

    #[test]
    fn mutated_inode_metadata_has_bounded_reads_and_never_panics() {
        use core::cell::Cell;

        struct Mutation<'a> { image: &'a Fixture, offset: u64, raw: Vec<u8>, reads: Cell<usize> }
        impl BlockReader for Mutation<'_> {
            fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
                let count = self.reads.get().checked_add(1)?;
                self.reads.set(count);
                if count > 256 || len > 65536 { return None; }
                if offset == self.offset && len == self.raw.len() { return Some(self.raw.clone()); }
                self.image.read_at(offset, len)
            }
        }
        let image = fixture("clean");
        let sb = Superblock::decode(&image.read_at(0, 512).unwrap(), MountMode::ReadOnly).unwrap();
        let root = sb.read_root(&image).unwrap();
        let bits = u32::from(sb.inodes_per_block_log);
        let offset = sb.fsb_offset(root.number >> bits).unwrap() + (root.number & ((1 << bits) - 1)) * u64::from(sb.inode_size);
        let original = image.read_at(offset, sb.inode_size as usize).unwrap();
        let mut random = 0x8a5cd789635d2dffu64;
        for _ in 0..2048 {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            let mut raw = original.clone();
            let at = 176 + random as usize % (raw.len() - 176);
            raw[at] ^= (random >> 32) as u8 | 1;
            update_checksum(&mut raw, 100);
            let mutation = Mutation { image: &image, offset, raw, reads: Cell::new(0) };
            if let Ok(inode) = sb.read_inode(&mutation, root.number) {
                let _ = sb.read_dir(&mutation, &inode);
                let _ = sb.read_file(&mutation, &inode, 0, 4096);
                let _ = sb.xattrs(&mutation, &inode);
            }
            assert!(mutation.reads.get() <= 256);
        }
    }

    #[test]
    fn fixture_remote_links_and_node_attributes() {
        for name in ["clean", "xattrs"] {
            let image = fixture(name);
            let sb = Superblock::decode(&image.read_at(0, 512).unwrap(), MountMode::ReadOnly).unwrap();
            let root = sb.read_root(&image).unwrap();
            let entries = sb.read_dir(&image, &root).unwrap();
            for (link, length) in [(b"link-local".as_slice(), 6), (b"link-remote".as_slice(), 700)] {
                let entry = entries.iter().find(|entry| entry.name == link).unwrap();
                let inode = sb.read_inode(&image, entry.inode).unwrap();
                assert_eq!(sb.read_link(&image, &inode).unwrap().len(), length);
            }
            if name == "xattrs" {
                let entry = entries.iter().find(|entry| entry.name == b"node").unwrap();
                let inode = sb.read_inode(&image, entry.inode).unwrap();
                assert_eq!(sb.xattrs(&image, &inode).unwrap().iter().filter(|attr| attr.flags & 8 == 0 && attr.name.starts_with(b"node")).count(), 150);
            }
        }
    }

    #[test]
    fn unwritten_fixture_extent_reads_as_zero() {
        let image = fixture("sparse");
        let sb = Superblock::decode(&image.read_at(0, 512).unwrap(), MountMode::ReadOnly).unwrap();
        let root = sb.read_root(&image).unwrap();
        let entries = sb.read_dir(&image, &root).unwrap();
        let entry = entries.iter().find(|entry| entry.name == b"extents").unwrap();
        let inode = sb.read_inode(&image, entry.inode).unwrap();
        assert!(sb.extents(&image, &inode).unwrap().iter().any(|extent| extent.unwritten));
        assert_eq!(sb.read_file(&image, &inode, 32 * 1024 * 1024, 4096).unwrap(), alloc::vec![0; 4096]);
    }

    #[test]
    fn fixture_acl_conversion_covers_access_and_default() {
        let image = fixture("xattrs");
        let sb = Superblock::decode(&image.read_at(0, 512).unwrap(), MountMode::ReadOnly).unwrap();
        let root = sb.read_root(&image).unwrap();
        let entries = sb.read_dir(&image, &root).unwrap();
        for (file, name) in [(b"acl".as_slice(), b"SGI_ACL_FILE".as_slice()), (b"acl-dir".as_slice(), b"SGI_ACL_DEFAULT".as_slice())] {
            let entry = entries.iter().find(|entry| entry.name == file).unwrap();
            let inode = sb.read_inode(&image, entry.inode).unwrap();
            let attrs = sb.xattrs(&image, &inode).unwrap();
            let acl = attrs.iter().find(|attr| attr.name == name && attr.flags & 2 != 0).unwrap();
            let encoded = posix_acl(&acl.value).unwrap();
            assert_eq!(&encoded[..4], &2u32.to_le_bytes());
            assert_eq!(encoded.len(), 44);
            assert_eq!(&encoded[12..20], &[2, 0, 4, 0, 210, 4, 0, 0]);
        }
    }

    #[test]
    fn remote_symlink_checksum_is_checked() {
        let image = fixture("clean");
        let sb = Superblock::decode(&image.read_at(0, 512).unwrap(), MountMode::ReadOnly).unwrap();
        let root = sb.read_root(&image).unwrap();
        let entries = sb.read_dir(&image, &root).unwrap();
        let entry = entries.iter().find(|entry| entry.name == b"link-remote").unwrap();
        let inode = sb.read_inode(&image, entry.inode).unwrap();
        let extent = sb.extents(&image, &inode).unwrap()[0];
        let offset = sb.fsb_offset(extent.physical).unwrap();
        let damaged = ModifiedLog { image: &image, offset: offset + 128 };
        assert_eq!(sb.read_link(&damaged, &inode), Err(Error::Corrupt));
    }

    #[test]
    fn classic_extent_counters_are_accepted() {
        struct InodeOverride<'a> { image: &'a Fixture, offset: u64, raw: Vec<u8> }
        impl BlockReader for InodeOverride<'_> {
            fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
                if offset == self.offset && len == self.raw.len() { Some(self.raw.clone()) } else { self.image.read_at(offset, len) }
            }
        }
        let image = fixture("sparse");
        let sb = Superblock::decode(&image.read_at(0, 512).unwrap(), MountMode::ReadOnly).unwrap();
        let root = sb.read_root(&image).unwrap();
        let entries = sb.read_dir(&image, &root).unwrap();
        let entry = entries.iter().find(|entry| entry.name == b"extents").unwrap();
        let bits = u32::from(sb.inodes_per_block_log);
        let offset = sb.fsb_offset(entry.inode >> bits).unwrap() + (entry.inode & ((1 << bits) - 1)) * u64::from(sb.inode_size);
        let mut raw = image.read_at(offset, sb.inode_size as usize).unwrap();
        let count = be64(&raw, 24).unwrap();
        let flags = be64(&raw, 120).unwrap() & !16;
        raw[120..128].copy_from_slice(&flags.to_be_bytes());
        raw[76..80].copy_from_slice(&(count as u32).to_be_bytes());
        raw[80..82].copy_from_slice(&0u16.to_be_bytes());
        update_checksum(&mut raw, 100);
        let source = InodeOverride { image: &image, offset, raw };
        let inode = sb.read_inode(&source, entry.inode).unwrap();
        assert_eq!(sb.extents(&source, &inode).unwrap().len(), count as usize);
    }

    #[test]
    fn fragmented_btree_preserves_data_and_holes() {
        let image = fixture("fragmented");
        let sb = Superblock::decode(&image.read_at(0, 512).unwrap(), MountMode::ReadOnly).unwrap();
        let root = sb.read_root(&image).unwrap();
        let entries = sb.read_dir(&image, &root).unwrap();
        let entry = entries.iter().find(|entry| entry.name == b"extents").unwrap();
        let inode = sb.read_inode(&image, entry.inode).unwrap();
        assert_eq!(inode.format, 3);
        assert_eq!(sb.extents(&image, &inode).unwrap().len(), 1200);
        for index in [0, 400, 1199] {
            let offset = index * 8192;
            assert_eq!(sb.read_file(&image, &inode, offset, 4096).unwrap(), alloc::vec![65 + (index % 26) as u8; 4096]);
            if index < 1199 { assert_eq!(sb.read_file(&image, &inode, offset + 4096, 4096).unwrap(), alloc::vec![0; 4096]); }
        }
    }

    #[test]
    fn bmap_checksum_is_checked_before_use() {
        let image = fixture("fragmented");
        let sb = Superblock::decode(&image.read_at(0, 512).unwrap(), MountMode::ReadOnly).unwrap();
        let root = sb.read_root(&image).unwrap();
        let entries = sb.read_dir(&image, &root).unwrap();
        let entry = entries.iter().find(|entry| entry.name == b"extents").unwrap();
        let inode = sb.read_inode(&image, entry.inode).unwrap();
        let max = (inode.data_fork.len() - 4) / 16;
        let block = be64(&inode.data_fork, 4 + max * 8).unwrap();
        let damaged = ModifiedLog { image: &image, offset: sb.fsb_offset(block).unwrap() + 128 };
        assert_eq!(sb.extents(&damaged, &inode), Err(Error::Corrupt));
    }

    #[test]
    fn directory_data_holes_do_not_hide_later_blocks() {
        let image = fixture("dirs");
        let sb = Superblock::decode(&image.read_at(0, 512).unwrap(), MountMode::ReadOnly).unwrap();
        let root = sb.read_root(&image).unwrap();
        let entries = sb.read_dir(&image, &root).unwrap();
        let entry = entries.iter().find(|entry| entry.name == b"block").unwrap();
        let mut inode = sb.read_inode(&image, entry.inode).unwrap();
        assert_eq!(inode.format, 2);
        assert_eq!(inode.nextents, 1);
        let original = be64(&inode.data_fork, 0).unwrap();
        inode.data_fork[..8].copy_from_slice(&(original + (1 << 9)).to_be_bytes());
        inode.size += u64::from(sb.block_size());
        let listing = sb.read_dir(&image, &inode).unwrap();
        assert_eq!(listing.len(), 42);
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
