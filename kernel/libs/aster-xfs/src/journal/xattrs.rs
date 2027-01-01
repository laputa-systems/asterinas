// SPDX-License-Identifier: MPL-2.0

//! Extended attributes that a file has in its inode, with the record of its names.

use alloc::{vec, vec::Vec};

use super::{
    AttributeChange, HAS_XATTRS, INODE_LOCAL_ATTRIBUTES, InodeUpdate, Journal, JournalError, LOCAL_FORMAT, SECTOR, change_superblock,
    create::DEVICE_FORMAT, extent_tree::{EXTENTS_FORMAT, Fork}, write::{APPEND_ONLY, IMMUTABLE},
};
use crate::{BlockReader, Error, Inode, SectorDevice, Xattr, be16};

/// Marks an attribute that records a name of the file and the directory that has it.
const PARENT_ATTRIBUTE: u8 = 8;
/// Marks an attribute whose value is not all on the disk.
const INCOMPLETE_ATTRIBUTE: u8 = 0x80;
/// The bits that tell attributes with the same name apart.
const NAMESPACES: u8 = 0x0e;
/// Linux keeps room for the root of an extent tree with two pointers in each fork.
const MIN_DATA_FORK: usize = 40;
const MIN_ATTRIBUTE_FORK: usize = 36;
/// The length and the count of the attributes.
const HEADER: usize = 4;

/// The attributes that have the same prefix in their names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum XattrNamespace {
    User = 0,
    Trusted = 2,
    Security = 4,
}

impl XattrNamespace {
    /// Returns whether a complete attribute is in this namespace.
    pub fn has(self, xattr: &Xattr) -> bool { xattr.flags & (NAMESPACES | INCOMPLETE_ATTRIBUTE) == self as u8 }
}

/// A new value of an extended attribute, or none to remove it.
#[derive(Clone, Copy, Debug)]
pub struct XattrChange<'a> {
    pub namespace: XattrNamespace,
    /// The name without the prefix of its namespace.
    pub name: &'a [u8],
    pub value: Option<&'a [u8]>,
}

impl Journal {
    /// Durably changes an extended attribute and other attributes of a file in one transaction.
    ///
    /// The removal of an attribute that the file does not have is not an error.
    ///
    /// # Errors
    /// Returns `Refused` for invalid or unsupported updates, for a file with
    /// attributes outside its inode, and for one whose inode has no room for the
    /// value, `DataFailed` if the volume could not be marked as one with
    /// attributes, `ShutDown` after an earlier failure, and `Interrupted` when the
    /// transaction's publication fails.
    pub fn set_xattr(
        &mut self, device: &mut impl SectorDevice, inode: u64, change: AttributeChange, xattr: XattrChange<'_>,
    ) -> Result<(), JournalError> {
        let head = self.head.ok_or(JournalError::ShutDown)?;
        let update = self.prepare_xattr(device, inode, change, xattr)?;
        let publication = self.prepare_transaction(device, head, &[], &[update])?;
        if !self.has_xattrs {
            // Volumes without attributes can have this flag, so a crash before the transaction does no harm.
            change_superblock(device, |sector| sector[101] |= HAS_XATTRS as u8).map_err(|_| JournalError::DataFailed)?;
            self.has_xattrs = true;
        }
        self.publish(device, publication)
    }

    fn prepare_xattr(
        &self, device: &impl BlockReader, inode: u64, change: AttributeChange, xattr: XattrChange<'_>,
    ) -> Result<InodeUpdate, Error> {
        let (mut file, home, old) = self.read_file(device, inode)?;
        if be16(&old, 90)? & (IMMUTABLE | APPEND_ONLY) != 0 { return Err(Error::Unsupported); }
        let mut raw = old.clone();
        let has_none = file.attr_format == EXTENTS_FORMAT && file.attr_nextents == 0;
        let mut attributes = if has_none { ShortAttributes::empty() } else { ShortAttributes::read(&file)? };
        attributes.remove(|flags, name, _| flags & NAMESPACES == xattr.namespace as u8 && name == xattr.name)?;
        if let Some(value) = xattr.value { attributes.append(xattr.namespace as u8, xattr.name, value)?; }
        attributes.make_room(&mut file, &mut raw)?;
        raw[83] = LOCAL_FORMAT;
        let core = self.log_dinode(&raw, inode, change)?;
        Ok(InodeUpdate { number: inode, home, old, core, forks: vec![attributes.into_fork()], next_deleted: None })
    }
}

/// The attributes of a file that has them in its inode.
pub(super) struct ShortAttributes(Vec<u8>);

impl ShortAttributes {
    pub(super) fn empty() -> Self { Self(vec![0; HEADER]) }

    /// # Errors
    /// Returns `Unsupported` if the attributes have blocks of their own.
    pub(super) fn read(file: &Inode) -> Result<Self, Error> {
        if file.attr_format != LOCAL_FORMAT { return Err(Error::Unsupported); }
        let size = usize::from(be16(&file.attr_fork, 0)?);
        if size < HEADER { return Err(Error::Corrupt); }
        Ok(Self(file.attr_fork.get(..size).ok_or(Error::Corrupt)?.to_vec()))
    }

    /// Adds an attribute after the others.
    ///
    /// # Errors
    /// Returns `Unsupported` for a name or a value that only attributes with blocks can have.
    pub(super) fn append(&mut self, flags: u8, name: &[u8], value: &[u8]) -> Result<(), Error> {
        let Self(image) = self;
        let name_bytes = u8::try_from(name.len()).ok().filter(|bytes| *bytes != 0).ok_or(Error::Unsupported)?;
        let value_bytes = u8::try_from(value.len()).map_err(|_| Error::Unsupported)?;
        image[2] = image[2].checked_add(1).ok_or(Error::Unsupported)?;
        image.extend([name_bytes, value_bytes, flags]);
        image.extend(name);
        image.extend(value);
        Ok(())
    }

    /// Removes the first attribute whose flags, name and value match, and returns whether there was one.
    fn remove(&mut self, matches: impl Fn(u8, &[u8], &[u8]) -> bool) -> Result<bool, Error> {
        let Self(image) = self;
        let mut start = HEADER;
        for _ in 0..image[2] {
            let [name_bytes, value_bytes, flags] = *image.get(start..start + 3).and_then(|header| header.as_array()).ok_or(Error::Corrupt)?;
            let value = start + 3 + usize::from(name_bytes);
            let end = value + usize::from(value_bytes);
            if matches(flags, image.get(start + 3..value).ok_or(Error::Corrupt)?, image.get(value..end).ok_or(Error::Corrupt)?) {
                image.drain(start..end);
                image[2] -= 1;
                return Ok(true);
            }
            start = end;
        }
        Ok(false)
    }

    /// Records a name in a directory of this generation.
    pub(super) fn add_parent(&mut self, name: &[u8], directory: u64, generation: u32) -> Result<(), Error> {
        let mut parent = directory.to_be_bytes().to_vec();
        parent.extend(generation.to_be_bytes());
        self.append(PARENT_ATTRIBUTE, name, &parent)
    }

    /// # Errors
    /// Returns `Corrupt` if there is no record of this name in this directory.
    pub(super) fn remove_parent(&mut self, name: &[u8], directory: u64) -> Result<(), Error> {
        let is_parent = |flags: u8, found: &[u8], parent: &[u8]| {
            flags & PARENT_ATTRIBUTE != 0 && found == name && parent.starts_with(&directory.to_be_bytes())
        };
        if self.remove(is_parent)? { Ok(()) } else { Err(Error::Corrupt) }
    }

    /// Takes room for the attributes from the data fork of a file if they need it.
    ///
    /// # Errors
    /// Returns `Unsupported` if the inode does not have the room.
    pub(super) fn make_room(&self, file: &mut Inode, raw: &mut [u8]) -> Result<(), Error> {
        let bytes = self.0.len();
        // A transaction changes one sector of an inode, so the attributes must be in the first one.
        let end = raw.len().min(SECTOR) - 176;
        let start = usize::from(raw[82]) * 8;
        if start != 0 && start + bytes <= end { return Ok(()); }
        let used = match file.format {
            // A device number always has the same room.
            DEVICE_FORMAT if start == 0 && end - 8 >= bytes => {
                raw[82] = 1;
                return Ok(());
            }
            LOCAL_FORMAT => file.size as usize,
            EXTENTS_FORMAT => file.nextents as usize * 16,
            _ => return Err(Error::Unsupported),
        };
        let units = end.checked_sub(bytes.max(MIN_ATTRIBUTE_FORK)).ok_or(Error::Unsupported)? / 8;
        if units * 8 < used.max(MIN_DATA_FORK) { return Err(Error::Unsupported); }
        raw[82] = units as u8;
        file.data_fork.truncate(units * 8);
        Ok(())
    }

    pub(super) fn into_fork(self) -> Fork {
        let Self(mut image) = self;
        let bytes = image.len() as u16;
        image[..2].copy_from_slice(&bytes.to_be_bytes());
        Fork { format: LOCAL_FORMAT, field: INODE_LOCAL_ATTRIBUTES, image }
    }
}
