// SPDX-License-Identifier: MPL-2.0

use alloc::vec::Vec;

use crate::{be16, be32, be64, checksum, BlockReader, Error, Extent, Inode, Superblock};

/// An XFS attribute with its raw name, value and on-disk namespace flags.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Xattr {
    pub name: Vec<u8>,
    pub value: Vec<u8>,
    pub flags: u8,
}

fn attr(name: &[u8], value: &[u8], flags: u8) -> Result<Xattr, Error> {
    if name.is_empty() || name.len() > 255 || flags & !0x8f != 0 || (flags & 0x0e).count_ones() > 1
        || (flags & 8 == 0 && name.contains(&0)) { return Err(Error::Corrupt); }
    Ok(Xattr { name: name.to_vec(), value: value.to_vec(), flags })
}

impl Superblock {
    fn attr_block(&self, reader: &impl BlockReader, map: &[Extent], logical: u64) -> Result<(u64, Vec<u8>), Error> {
        let extent = map.iter().find(|e| e.logical <= logical && logical < e.logical + u64::from(e.blocks)).ok_or(Error::Corrupt)?;
        if extent.unwritten { return Err(Error::Corrupt); }
        let offset = self.fsb_offset(extent.physical + logical - extent.logical)?;
        let bytes = reader.read_at(offset, self.block_size as usize).ok_or(Error::Io)?;
        if bytes.len() != self.block_size as usize { return Err(Error::Io); }
        Ok((offset, bytes))
    }

    fn attr_remote(&self, reader: &impl BlockReader, inode: &Inode, map: &[Extent], first: u64, length: usize) -> Result<Vec<u8>, Error> {
        if length > 65536 { return Err(Error::Corrupt); }
        let mut result = Vec::new();
        let mut logical = first;
        while result.len() < length {
            let (offset, data) = self.attr_block(reader, map, logical)?;
            if be32(&data, 0)? != 0x5841524d || be32(&data, 4)? as usize != result.len()
                || data.get(16..32) != Some(self.uuid.as_slice()) || be64(&data, 32)? != inode.number
                || be64(&data, 40)? != offset / 512 { return Err(Error::Corrupt); }
            checksum(&data, 12)?;
            let bytes = usize::try_from(be32(&data, 8)?).map_err(|_| Error::Corrupt)?;
            if bytes == 0 || bytes > data.len() - 56 || bytes > length - result.len() { return Err(Error::Corrupt); }
            result.extend_from_slice(&data[56..56 + bytes]);
            logical = logical.checked_add(1).ok_or(Error::Corrupt)?;
        }
        Ok(result)
    }

    #[expect(clippy::too_many_arguments, reason = "the recursion threads its traversal state through each call")]
    fn attr_tree(&self, reader: &impl BlockReader, inode: &Inode, map: &[Extent], logical: u64, depth: usize, seen: &mut Vec<u64>, result: &mut Vec<Xattr>) -> Result<(), Error> {
        if depth > 5 || seen.len() as u64 >= inode.blocks || seen.contains(&logical) { return Err(Error::Corrupt); }
        seen.push(logical);
        let (offset, data) = self.attr_block(reader, map, logical)?;
        if be64(&data, 16)? != offset / 512 || data.get(32..48) != Some(self.uuid.as_slice()) || be64(&data, 48)? != inode.number { return Err(Error::Corrupt); }
        checksum(&data, 12)?;
        let magic = be16(&data, 8)?;
        let count = usize::from(be16(&data, 56)?);
        if count > (data.len() - 64) / 8 { return Err(Error::Corrupt); }
        if magic == 0x3ebe {
            let level = be16(&data, 58)?;
            if level == 0 || level > 5 || count == 0 { return Err(Error::Corrupt); }
            for index in 0..count {
                let next = u64::from(be32(&data, 64 + index * 8 + 4)?);
                self.attr_tree(reader, inode, map, next, depth + 1, seen, result)?;
            }
            return Ok(());
        }
        if magic != 0x3bee || count > (data.len() - 80) / 8 { return Err(Error::Corrupt); }
        for index in 0..count {
            let entry = 80 + index * 8;
            let at = usize::from(be16(&data, entry + 4)?);
            let flags = *data.get(entry + 6).ok_or(Error::Corrupt)?;
            if at < 80 + count * 8 { return Err(Error::Corrupt); }
            if flags & 1 != 0 {
                let value_len = usize::from(be16(&data, at)?);
                let name_len = usize::from(*data.get(at + 2).ok_or(Error::Corrupt)?);
                let name = data.get(at + 3..at + 3 + name_len).ok_or(Error::Corrupt)?;
                let value = data.get(at + 3 + name_len..at + 3 + name_len + value_len).ok_or(Error::Corrupt)?;
                result.push(attr(name, value, flags)?);
            } else {
                let block = u64::from(be32(&data, at)?);
                let value_len = usize::try_from(be32(&data, at + 4)?).map_err(|_| Error::Corrupt)?;
                let name_len = usize::from(*data.get(at + 8).ok_or(Error::Corrupt)?);
                let name = data.get(at + 9..at + 9 + name_len).ok_or(Error::Corrupt)?;
                let value = self.attr_remote(reader, inode, map, block, value_len)?;
                result.push(attr(name, &value, flags)?);
            }
        }
        Ok(())
    }

    pub(crate) fn validate_replayed_attr_blocks(
        &self, reader: &impl BlockReader, inode: &Inode, required: &[u64],
    ) -> Result<(), Error> {
        if inode.attr_fork.is_empty() || inode.attr_format == 1 { return Err(Error::Corrupt); }
        let mut fork = inode.clone();
        fork.format = inode.attr_format;
        fork.nextents = inode.attr_nextents;
        fork.data_fork = inode.attr_fork.clone();
        let map = self.extents(reader, &fork)?;
        let mut seen = Vec::new();
        let mut attrs = Vec::new();
        self.attr_tree(reader, inode, &map, 0, 0, &mut seen, &mut attrs)?;
        if attrs.iter().any(|attr| attr.flags & 0x80 != 0) { return Err(Error::Unsupported); }
        for &offset in required {
            let mut found = false;
            for &logical in &seen {
                if self.attr_block(reader, &map, logical)?.0 == offset { found = true; break; }
            }
            if !found { return Err(Error::Corrupt); }
        }
        Ok(())
    }

    /// Reads byte-preserving XFS extended attributes.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid metadata or a failed read.
    pub fn xattrs(&self, reader: &impl BlockReader, inode: &Inode) -> Result<Vec<Xattr>, Error> {
        // Linux can give an inode the room for attributes before the first one.
        if inode.attr_fork.is_empty() || inode.attr_format == 2 && inode.attr_nextents == 0 { return Ok(Vec::new()); }
        let data = &inode.attr_fork;
        let mut result = Vec::new();
        if inode.attr_format == 1 {
            let total = usize::from(be16(data, 0)?);
            let count = usize::from(*data.get(2).ok_or(Error::Corrupt)?);
            if total < 4 || total > data.len() { return Err(Error::Corrupt); }
            let mut pos = 4;
            for _ in 0..count {
                let name_len = usize::from(*data.get(pos).ok_or(Error::Corrupt)?);
                let value_len = usize::from(*data.get(pos + 1).ok_or(Error::Corrupt)?);
                let flags = *data.get(pos + 2).ok_or(Error::Corrupt)?;
                let end = pos + 3 + name_len + value_len;
                if end > total { return Err(Error::Corrupt); }
                result.push(attr(&data[pos + 3..pos + 3 + name_len], &data[pos + 3 + name_len..end], flags)?);
                pos = end;
            }
            if pos != total { return Err(Error::Corrupt); }
        } else {
            let mut fork = inode.clone();
            fork.format = inode.attr_format;
            fork.nextents = inode.attr_nextents;
            fork.data_fork = data.clone();
            let map = self.extents(reader, &fork)?;
            self.attr_tree(reader, inode, &map, 0, 0, &mut Vec::new(), &mut result)?;
        }
        Ok(result)
    }
}

/// Converts an XFS ACL value into the Linux POSIX ACL xattr representation.
///
/// # Errors
///
/// Returns an error for a malformed ACL.
pub fn posix_acl(value: &[u8]) -> Result<Vec<u8>, Error> {
    let count = usize::try_from(be32(value, 0)?).map_err(|_| Error::Corrupt)?;
    if count > (65536 - 4) / 12 || count.checked_mul(12).and_then(|n| n.checked_add(4)) != Some(value.len()) { return Err(Error::Corrupt); }
    let mut result = Vec::with_capacity(4 + count * 8);
    result.extend_from_slice(&2u32.to_le_bytes());
    for index in 0..count {
        let at = 4 + index * 12;
        let tag = be32(value, at)?;
        let id = be32(value, at + 4)?;
        let perm = be16(value, at + 8)?;
        if !matches!(tag, 1 | 2 | 4 | 8 | 16 | 32) || perm > 7 { return Err(Error::Corrupt); }
        result.extend_from_slice(&(tag as u16).to_le_bytes());
        result.extend_from_slice(&perm.to_le_bytes());
        result.extend_from_slice(&(if tag == 2 || tag == 8 { id } else { u32::MAX }).to_le_bytes());
    }
    Ok(result)
}

/// Converts a Linux POSIX ACL xattr into the XFS representation.
///
/// # Errors
///
/// Returns an error for a malformed ACL.
pub fn encode_posix_acl(value: &[u8]) -> Result<Vec<u8>, Error> {
    let entries = value.strip_prefix(&2u32.to_le_bytes()).ok_or(Error::Corrupt)?;
    let (entries, []) = entries.as_chunks::<8>() else { return Err(Error::Corrupt) };
    let mut result = (entries.len() as u32).to_be_bytes().to_vec();
    for &[tag, tag_high, perm, perm_high, ref id @ ..] in entries {
        result.extend_from_slice(&[0, 0, tag_high, tag]);
        let id = if tag == 2 || tag == 8 { u32::from_le_bytes(*id) } else { u32::MAX };
        result.extend_from_slice(&id.to_be_bytes());
        result.extend_from_slice(&[perm_high, perm, 0, 0]);
    }
    Ok(result)
}
