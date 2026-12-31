// SPDX-License-Identifier: MPL-2.0

use alloc::{vec, vec::Vec};

use crate::{be16, be32, be64, checksum, space::LoggedBuffer, BlockReader, Error, Inode, Superblock};

/// The log's buffer type of a block that holds a symbolic link.
pub(crate) const SYMLINK_BUFFER: u8 = 9;
pub(crate) const SYMLINK_MAGIC: u32 = 0x5853_4c4d;
const SYMLINK_HEADER: usize = 56;
/// The longest target of a symbolic link that Linux reads.
pub const MAX_SYMLINK_BYTES: usize = 1024;

/// Returns the block that holds a whole symbolic link.
///
/// # Errors
/// Returns `Unsupported` if the target needs several blocks.
pub(crate) fn symlink_block(superblock: &Superblock, inode: u64, offset: u64, target: &[u8]) -> Result<LoggedBuffer, Error> {
    let mut image = vec![0; superblock.block_size as usize];
    image[..4].copy_from_slice(&SYMLINK_MAGIC.to_be_bytes());
    image[8..12].copy_from_slice(&(target.len() as u32).to_be_bytes());
    image[16..32].copy_from_slice(&superblock.uuid);
    image[32..40].copy_from_slice(&inode.to_be_bytes());
    image[40..48].copy_from_slice(&(offset / 512).to_be_bytes());
    image.get_mut(SYMLINK_HEADER..SYMLINK_HEADER + target.len()).ok_or(Error::Unsupported)?.copy_from_slice(target);
    Ok(LoggedBuffer { offset, kind: SYMLINK_BUFFER, image, replaces_unused: true })
}

/// A validated mapping between logical and physical filesystem blocks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Extent {
    pub logical: u64,
    pub physical: u64,
    pub blocks: u32,
    pub unwritten: bool,
}

/// A validated file mapping retained for repeated reads.
#[derive(Clone, Debug)]
pub struct FileMapping {
    uuid: [u8; 16],
    inode: Inode,
    extents: Vec<Extent>,
}

impl FileMapping {
    /// Returns the validated on-disk extents.
    pub fn extents(&self) -> &[Extent] { &self.extents }
}

impl Extent {
    fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let high = be64(bytes, 0)?;
        let low = be64(bytes, 8)?;
        let extent = Self {
            logical: Self::logical_of(high),
            physical: ((high & 0x1ff) << 43) | (low >> 21),
            blocks: (low & ((1 << 21) - 1)) as u32,
            unwritten: high >> 63 != 0,
        };
        if extent.blocks == 0 { return Err(Error::Corrupt); }
        Ok(extent)
    }

    /// Returns the first file block of an extent from the first half of its record.
    pub(crate) fn logical_of(high: u64) -> u64 { (high >> 9) & ((1 << 54) - 1) }

    /// Returns the two halves of the extent's record.
    pub(crate) fn encode(&self) -> [u64; 2] {
        let high = u64::from(self.unwritten) << 63 | self.logical << 9 | self.physical >> 43;
        [high, self.physical << 21 | u64::from(self.blocks)]
    }
}

impl Superblock {
    fn check_extent(&self, extent: Extent, extents: &mut Vec<Extent>) -> Result<(), Error> {
        let last = extent.physical.checked_add(u64::from(extent.blocks) - 1).ok_or(Error::Corrupt)?;
        let first_offset = self.fsb_offset(extent.physical)?;
        let last_offset = self.fsb_offset(last)?;
        if last_offset != first_offset.checked_add(u64::from(extent.blocks - 1) * u64::from(self.block_size)).ok_or(Error::Corrupt)? {
            return Err(Error::Corrupt);
        }
        if let Some(previous) = extents.last()
            && previous.logical.checked_add(u64::from(previous.blocks)).ok_or(Error::Corrupt)? > extent.logical
        {
            return Err(Error::Corrupt);
        }
        extents.push(extent);
        Ok(())
    }

    #[expect(clippy::too_many_arguments, reason = "a recursive walk carries its state")]
    fn read_bmap_node(
        &self, reader: &impl BlockReader, inode: &Inode, fsb: u64, level: u16, seen: &mut Vec<u64>, extents: &mut Vec<Extent>,
        visit: &mut impl FnMut(u64, &[u8]),
    ) -> Result<(), Error> {
        if seen.len() as u64 >= inode.blocks || seen.contains(&fsb) { return Err(Error::Corrupt); }
        seen.push(fsb);
        let offset = self.fsb_offset(fsb)?;
        let data = reader.read_at(offset, self.block_size as usize).ok_or(Error::Io)?;
        if data.len() != self.block_size as usize || be32(&data, 0)? != 0x424d4133 || be16(&data, 4)? != level
            || be64(&data, 24)? != offset / 512 || data.get(40..56) != Some(self.uuid.as_slice())
            || be64(&data, 56)? != inode.number { return Err(Error::Corrupt); }
        checksum(&data, 64)?;
        let count = usize::from(be16(&data, 6)?);
        let max = (data.len() - 72) / 16;
        if count == 0 || count > max { return Err(Error::Corrupt); }
        visit(fsb, &data);
        if level == 0 {
            for index in 0..count {
                if extents.len() as u64 >= inode.nextents { return Err(Error::Corrupt); }
                let extent = Extent::decode(&data[72 + index * 16..72 + (index + 1) * 16])?;
                self.check_extent(extent, extents)?;
            }
        } else {
            let mut prior = None;
            for index in 0..count {
                let key = be64(&data, 72 + index * 8)?;
                if prior.is_some_and(|previous| key <= previous) { return Err(Error::Corrupt); }
                prior = Some(key);
                let pointer = be64(&data, 72 + max * 8 + index * 8)?;
                self.read_bmap_node(reader, inode, pointer, level - 1, seen, extents, visit)?;
            }
        }
        Ok(())
    }

    /// Reads and validates the data fork extent map.
    ///
    /// # Errors
    ///
    /// Returns an error for malformed metadata or failed reads.
    pub fn extents(&self, reader: &impl BlockReader, inode: &Inode) -> Result<Vec<Extent>, Error> {
        self.visit_extents(reader, inode, &mut |_, _| {})
    }

    /// Reads the extents of a directory or of attributes, which never have the same block twice.
    ///
    /// Reading all of them then takes no more memory than the volume has blocks.
    pub(crate) fn metadata_extents(&self, reader: &impl BlockReader, inode: &Inode) -> Result<Vec<Extent>, Error> {
        let extents = self.extents(reader, inode)?;
        let mut ranges: Vec<_> = extents.iter().map(|extent| (extent.physical, extent.physical + u64::from(extent.blocks))).collect();
        ranges.sort_unstable();
        if ranges.windows(2).any(|pair| pair[0].1 > pair[1].0) { return Err(Error::Corrupt); }
        Ok(extents)
    }

    /// Reads the data fork extent map and passes each block of its B-tree to `visit`, a parent before its children.
    pub(crate) fn visit_extents(
        &self, reader: &impl BlockReader, inode: &Inode, visit: &mut impl FnMut(u64, &[u8]),
    ) -> Result<Vec<Extent>, Error> {
        let mut extents = Vec::new();
        let mut seen = Vec::new();
        match inode.format {
            1 if inode.nextents == 0 => return Ok(extents),
            2 => {
                let count = usize::try_from(inode.nextents).map_err(|_| Error::Corrupt)?;
                if count > inode.data_fork.len() / 16 { return Err(Error::Corrupt); }
                for entry in inode.data_fork[..count * 16].as_chunks::<16>().0 {
                    self.check_extent(Extent::decode(entry)?, &mut extents)?;
                }
            }
            3 => {
                let level = be16(&inode.data_fork, 0)?;
                let count = usize::from(be16(&inode.data_fork, 2)?);
                let max = inode.data_fork.len().checked_sub(4).ok_or(Error::Corrupt)? / 16;
                if level == 0 || level > 9 || count == 0 || count > max { return Err(Error::Corrupt); }
                for index in 0..count {
                    let pointer = be64(&inode.data_fork, 4 + max * 8 + index * 8)?;
                    self.read_bmap_node(reader, inode, pointer, level - 1, &mut seen, &mut extents, visit)?;
                }
            }
            _ => return Err(Error::Corrupt),
        }
        if extents.len() as u64 != inode.nextents { return Err(Error::Corrupt); }
        Ok(extents)
    }

    /// Reads file data, returning zeros for holes and unwritten extents.
    ///
    /// # Errors
    ///
    /// Returns an error for malformed metadata or failed reads.
    pub fn read_file(&self, reader: &impl BlockReader, inode: &Inode, offset: u64, length: usize) -> Result<Vec<u8>, Error> {
        let mapping = self.file_mapping(reader, inode)?;
        self.read_mapped(reader, &mapping, offset, length)
    }

    /// Validates a file mapping for repeated read-only access.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid metadata or failed reads.
    pub fn file_mapping(&self, reader: &impl BlockReader, inode: &Inode) -> Result<FileMapping, Error> {
        Ok(FileMapping { uuid: self.uuid, inode: inode.clone(), extents: self.extents(reader, inode)? })
    }

    /// Reads bytes using a previously validated file mapping.
    ///
    /// # Errors
    ///
    /// Returns an error when the mapping belongs to a different filesystem or a read fails.
    pub fn read_mapped(&self, reader: &impl BlockReader, mapping: &FileMapping, offset: u64, length: usize) -> Result<Vec<u8>, Error> {
        if self.uuid != mapping.uuid { return Err(Error::Corrupt); }
        let inode = &mapping.inode;
        let count = usize::try_from(inode.size.saturating_sub(offset).min(length as u64)).map_err(|_| Error::Corrupt)?;
        if count == 0 { return Ok(Vec::new()); }
        if inode.format == 1 {
            let start = usize::try_from(offset).map_err(|_| Error::Corrupt)?;
            return Ok(inode.data_fork.get(start..start.checked_add(count).ok_or(Error::Corrupt)?).ok_or(Error::Corrupt)?.to_vec());
        }
        let mut result = vec![0; count];
        let block_size = u64::from(self.block_size);
        let end = offset.checked_add(count as u64).ok_or(Error::Corrupt)?;
        for extent in &mapping.extents {
            if extent.unwritten { continue; }
            let start = extent.logical.checked_mul(block_size).ok_or(Error::Corrupt)?;
            let extent_end = start.checked_add(u64::from(extent.blocks) * block_size).ok_or(Error::Corrupt)?;
            let from = offset.max(start);
            let to = end.min(extent_end);
            if from >= to { continue; }
            let disk = self.fsb_offset(extent.physical)?.checked_add(from - start).ok_or(Error::Corrupt)?;
            let size = usize::try_from(to - from).map_err(|_| Error::Corrupt)?;
            let bytes = reader.read_at(disk, size).ok_or(Error::Io)?;
            if bytes.len() != size { return Err(Error::Io); }
            let at = usize::try_from(from - offset).map_err(|_| Error::Corrupt)?;
            result[at..at + size].copy_from_slice(&bytes);
        }
        Ok(result)
    }
}

impl Superblock {
    /// Reads a symbolic link target, validating remote block headers.
    ///
    /// # Errors
    ///
    /// Returns an error for malformed link data or failed reads.
    pub fn read_link(&self, reader: &impl BlockReader, inode: &Inode) -> Result<Vec<u8>, Error> {
        if inode.mode & 0xf000 != 0xa000 || inode.size == 0 || inode.size > MAX_SYMLINK_BYTES as u64 { return Err(Error::Corrupt); }
        if inode.format == 1 { return self.read_file(reader, inode, 0, inode.size as usize); }
        let map = self.extents(reader, inode)?;
        let mut target = Vec::new();
        let mut expected_block = 0;
        for extent in map {
            if extent.unwritten || extent.logical != expected_block { return Err(Error::Corrupt); }
            for block in 0..extent.blocks {
                if target.len() == inode.size as usize { return Ok(target); }
                let offset = self.fsb_offset(extent.physical + u64::from(block))?;
                let bytes = reader.read_at(offset, self.block_size as usize).ok_or(Error::Io)?;
                if bytes.len() != self.block_size as usize || be32(&bytes, 0)? != SYMLINK_MAGIC
                    || be32(&bytes, 4)? as usize != target.len() || bytes.get(16..32) != Some(self.uuid.as_slice())
                    || be64(&bytes, 32)? != inode.number || be64(&bytes, 40)? != offset / 512 { return Err(Error::Corrupt); }
                checksum(&bytes, 12)?;
                let size = be32(&bytes, 8)? as usize;
                if size == 0 || size > bytes.len() - SYMLINK_HEADER || size > inode.size as usize - target.len() { return Err(Error::Corrupt); }
                target.extend_from_slice(&bytes[SYMLINK_HEADER..SYMLINK_HEADER + size]);
                expected_block += 1;
            }
        }
        if target.len() != inode.size as usize { return Err(Error::Corrupt); }
        Ok(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extent_descriptor_preserves_hole_and_unwritten_state() {
        let high = (17u64 << 9) | (1u64 << 63) | 3;
        let low = (42u64 << 21) | 7;
        let mut bytes = [0; 16];
        bytes[..8].copy_from_slice(&high.to_be_bytes());
        bytes[8..].copy_from_slice(&low.to_be_bytes());
        assert_eq!(Extent::decode(&bytes), Ok(Extent { logical: 17, physical: (3u64 << 43) | 42, blocks: 7, unwritten: true }));
        bytes[8..].copy_from_slice(&0u64.to_be_bytes());
        assert_eq!(Extent::decode(&bytes), Err(Error::Corrupt));
    }
}
