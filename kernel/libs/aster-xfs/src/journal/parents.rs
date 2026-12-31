// SPDX-License-Identifier: MPL-2.0

//! The record of its names that a file keeps in its attributes.

use alloc::{vec, vec::Vec};

use super::{INODE_LOCAL_ATTRIBUTES, LOCAL_FORMAT, extent_tree::{EXTENTS_FORMAT, Fork}};
use crate::{Error, Inode, be16};

/// Marks an attribute that records a name of the file and the directory that has it.
const PARENT_ATTRIBUTE: u8 = 8;
/// Linux keeps room for the root of an extent tree with two pointers.
const MIN_DATA_FORK: usize = 40;
/// The length and the count of the attributes.
const HEADER: usize = 4;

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

    /// Records a name in a directory of this generation.
    pub(super) fn add_parent(&mut self, name: &[u8], directory: u64, generation: u32) -> Result<(), Error> {
        let Self(image) = self;
        image[2] = image[2].checked_add(1).ok_or(Error::Unsupported)?;
        image.extend([u8::try_from(name.len()).map_err(|_| Error::Corrupt)?, 12, PARENT_ATTRIBUTE]);
        image.extend(name);
        image.extend(directory.to_be_bytes());
        image.extend(generation.to_be_bytes());
        Ok(())
    }

    /// # Errors
    /// Returns `Corrupt` if there is no record of this name in this directory.
    pub(super) fn remove_parent(&mut self, name: &[u8], directory: u64) -> Result<(), Error> {
        let Self(image) = self;
        let mut start = HEADER;
        for _ in 0..image[2] {
            let [name_bytes, value_bytes, flags] = *image.get(start..start + 3).and_then(|header| header.as_array()).ok_or(Error::Corrupt)?;
            let value = start + 3 + usize::from(name_bytes);
            let end = value + usize::from(value_bytes);
            let (found, parent) = (image.get(start + 3..value).ok_or(Error::Corrupt)?, image.get(value..end).ok_or(Error::Corrupt)?);
            if flags & PARENT_ATTRIBUTE != 0 && found == name && parent.starts_with(&directory.to_be_bytes()) {
                image.drain(start..end);
                image[2] -= 1;
                return Ok(());
            }
            start = end;
        }
        Err(Error::Corrupt)
    }

    /// Takes room for the attributes from the data fork of a file if they need it.
    ///
    /// # Errors
    /// Returns `Unsupported` if the inode does not have the room.
    pub(super) fn make_room(&self, file: &mut Inode, raw: &mut [u8]) -> Result<(), Error> {
        let bytes = self.0.len();
        if bytes <= file.attr_fork.len() { return Ok(()); }
        let used = match file.format {
            LOCAL_FORMAT => file.size as usize,
            EXTENTS_FORMAT => file.nextents as usize * 16,
            _ => return Err(Error::Unsupported),
        };
        let units = (raw.len() - 176).checked_sub(bytes).ok_or(Error::Unsupported)? / 8;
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
