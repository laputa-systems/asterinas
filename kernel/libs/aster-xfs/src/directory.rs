// SPDX-License-Identifier: MPL-2.0

use alloc::{vec, vec::Vec};

use crate::{be16, be32, be64, checksum, BlockReader, Error, Inode, Superblock};

/// A directory entry with its raw name, XFS type and directory position.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DirEntry {
    pub name: Vec<u8>,
    pub inode: u64,
    pub file_type: u8,
    pub offset: u64,
}

fn entry(name: &[u8], inode: u64, file_type: u8, offset: u64) -> Result<DirEntry, Error> {
    if name.is_empty() || name.len() > 255 || name.contains(&0) || name.contains(&b'/') || inode == 0 || file_type > 8 {
        return Err(Error::Corrupt);
    }
    Ok(DirEntry { name: name.to_vec(), inode, file_type, offset })
}

impl Superblock {
    /// Reads directory entries with stable on-disk offsets.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid directory metadata or I/O failure.
    pub fn read_dir(&self, reader: &impl BlockReader, inode: &Inode) -> Result<Vec<DirEntry>, Error> {
        if inode.mode & 0xf000 != 0x4000 { return Err(Error::Corrupt); }
        if inode.format == 1 {
            let data = inode.data_fork.get(..usize::try_from(inode.size).map_err(|_| Error::Corrupt)?).ok_or(Error::Corrupt)?;
            let count = usize::from(*data.first().ok_or(Error::Corrupt)?);
            let wide = *data.get(1).ok_or(Error::Corrupt)? != 0;
            let width = if wide { 8 } else { 4 };
            let parent = if wide { be64(data, 2)? } else { u64::from(be32(data, 2)?) };
            let mut result = vec![entry(b".", inode.number, 2, 0)?, entry(b"..", parent, 2, 1)?];
            let mut pos = 2 + width;
            for _ in 0..count {
                let len = usize::from(*data.get(pos).ok_or(Error::Corrupt)?);
                let offset = u64::from(be16(data, pos + 1)?);
                let name = data.get(pos + 3..pos + 3 + len).ok_or(Error::Corrupt)?;
                let file_type = *data.get(pos + 3 + len).ok_or(Error::Corrupt)?;
                let ino_offset = pos + 4 + len;
                let child = if wide { be64(data, ino_offset)? } else { u64::from(be32(data, ino_offset)?) };
                result.push(entry(name, child, file_type, offset / 8)?);
                pos = ino_offset.checked_add(width).ok_or(Error::Corrupt)?;
            }
            if pos != data.len() { return Err(Error::Corrupt); }
            return Ok(result);
        }
        let dir_size = usize::try_from(u64::from(self.block_size) << self.dir_block_log).map_err(|_| Error::Corrupt)?;
        let map = self.extents(reader, inode)?;
        let mut result = Vec::new();
        let block_size = u64::from(self.block_size);
        let count = inode.size.div_ceil(dir_size as u64);
        if count > self.data_blocks { return Err(Error::Corrupt); }
        for block in 0..count {
            let logical = block.checked_mul(dir_size as u64).ok_or(Error::Corrupt)?;
            let fsblock = logical / block_size;
            let Some(extent) = map.iter().find(|e| e.logical <= fsblock && fsblock < e.logical + u64::from(e.blocks)) else { continue };
            if extent.unwritten || fsblock + (dir_size as u64 / block_size) > extent.logical + u64::from(extent.blocks) { return Err(Error::Corrupt); }
            let physical = self.fsb_offset(extent.physical + fsblock - extent.logical)?;
            let data = reader.read_at(physical, dir_size).ok_or(Error::Io)?;
            if data.len() != dir_size || !matches!(be32(&data, 0)?, 0x58444233 | 0x58444433)
                || be64(&data, 8)? != physical / 512 || data.get(24..40) != Some(self.uuid.as_slice())
                || be64(&data, 40)? != inode.number { return Err(Error::Corrupt); }
            checksum(&data, 4)?;
            let end = if be32(&data, 0)? == 0x58444233 {
                let count = usize::try_from(be32(&data, dir_size - 8)?).map_err(|_| Error::Corrupt)?;
                dir_size.checked_sub(8).and_then(|n| n.checked_sub(count.checked_mul(8)?)).ok_or(Error::Corrupt)?
            } else { dir_size };
            let mut pos = 64usize;
            while pos < end {
                let start = pos;
                let length;
                if be16(&data, pos)? == 0xffff {
                    length = usize::from(be16(&data, pos + 2)?);
                    if length < 8 || length % 8 != 0 { return Err(Error::Corrupt); }
                } else {
                    let ino = be64(&data, pos)?;
                    let name_len = usize::from(*data.get(pos + 8).ok_or(Error::Corrupt)?);
                    let name = data.get(pos + 9..pos + 9 + name_len).ok_or(Error::Corrupt)?;
                    let file_type = *data.get(pos + 9 + name_len).ok_or(Error::Corrupt)?;
                    length = (12 + name_len + 7) & !7;
                    result.push(entry(name, ino, file_type, (logical + pos as u64) / 8)?);
                }
                pos = pos.checked_add(length).ok_or(Error::Corrupt)?;
                if pos > end || be16(&data, pos - 2)? as usize != start { return Err(Error::Corrupt); }
            }
            if pos != end { return Err(Error::Corrupt); }
        }
        Ok(result)
    }
}
