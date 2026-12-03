// SPDX-License-Identifier: MPL-2.0

use aster_block::{
    BLOCK_SIZE, BlockDevice, SECTOR_SIZE,
    access::BlockAccessGuard,
    bio::{BioDirection, BioSegment, BioStatus},
    id::{Bid, Sid},
};
use aster_xfs::{
    BlockReader, Error,
    recovery::{RmapHomeDevice, RmapRecoveryDevice},
};
use ostd::mm::io::util::HasVmReaderWriter;

use crate::prelude::*;

pub(super) struct DeviceReader(pub(super) Arc<dyn BlockDevice>);

impl BlockReader for DeviceReader {
    fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
        let offset = usize::try_from(offset).ok()?;
        let end = offset.checked_add(len)?;
        if len == 0 { return Some(Vec::new()); }
        let first = offset / BLOCK_SIZE;
        let blocks = end.div_ceil(BLOCK_SIZE).checked_sub(first)?;
        let segment = BioSegment::alloc(blocks, BioDirection::FromDevice).ok()?;
        if self.0.read_blocks(Bid::new(first as u64), vec![segment.clone()]).ok()? != BioStatus::Complete { return None; }
        let mut buffer = vec![0; blocks.checked_mul(BLOCK_SIZE)?];
        let mut reader = segment.reader().ok()?;
        let mut writer = VmWriter::from(buffer.as_mut_slice());
        if reader.read(&mut writer) != buffer.len() { return None; }
        let inner = offset - first * BLOCK_SIZE;
        Some(buffer.get(inner..inner.checked_add(len)?)?.to_vec())
    }
}


pub(super) struct RecoveryDevice<'a> {
    reader: &'a DeviceReader,
    _access: &'a BlockAccessGuard,
}

impl<'a> RecoveryDevice<'a> {
    pub(super) fn new(reader: &'a DeviceReader, access: &'a BlockAccessGuard) -> Self {
        Self { reader, _access: access }
    }

    fn supports_atomic(&self, offset: u64, sectors: usize) -> bool {
        let Ok(offset) = usize::try_from(offset) else { return false; };
        offset.is_multiple_of(SECTOR_SIZE)
            && (offset / SECTOR_SIZE).checked_add(sectors)
                .is_some_and(|end| end <= self.reader.0.metadata().nr_sectors)
            && self.reader.0.supports_atomic_write(Sid::from_offset(offset), sectors as u64)
    }

    fn write_atomic(&self, offset: u64, bytes: &[u8]) -> core::result::Result<(), Error> {
        let offset = usize::try_from(offset).map_err(|_| Error::Unsupported)?;
        self.reader.0.write_atomic(offset, bytes).map_err(|_| Error::Io)
    }
}

impl BlockReader for RecoveryDevice<'_> {
    fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
        self.reader.read_at(offset, len)
    }
}

impl RmapHomeDevice for RecoveryDevice<'_> {
    fn supports_atomic_sector(&self, offset: u64) -> bool {
        self.supports_atomic(offset, 1)
    }

    fn write_atomic_sector(&mut self, offset: u64, bytes: &[u8; SECTOR_SIZE]) -> core::result::Result<(), Error> {
        self.write_atomic(offset, bytes)
    }

    fn flush(&mut self) -> core::result::Result<(), Error> {
        if self.reader.0.sync().map_err(|_| Error::Io)? != BioStatus::Complete {
            return Err(Error::Io);
        }
        Ok(())
    }
}

impl RmapRecoveryDevice for RecoveryDevice<'_> {
    fn supports_atomic_checkpoint(&self, offset: u64) -> bool {
        self.supports_atomic(offset, 2)
    }

    fn write_atomic_checkpoint(&mut self, offset: u64, bytes: &[u8; 2 * SECTOR_SIZE]) -> core::result::Result<(), Error> {
        self.write_atomic(offset, bytes)
    }
}
