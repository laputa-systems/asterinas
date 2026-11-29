// SPDX-License-Identifier: MPL-2.0

//! Implements `aster_ext4`'s `BlockReader` over a kernel block device.

use aster_block::{
    BLOCK_SIZE, BlockDevice, SECTOR_SIZE,
    bio::{BioDirection, BioSegment, BioStatus},
    id::{Bid, Sid},
};
use aster_ext4::{
    SUPER_BLOCK_OFFSET,
    reader::{BlockReader, BlockWriter},
    recovery::{RecoveryDevice, ReplayDevice, recover_internal_journal},
};
use ostd::mm::io::util::HasVmReaderWriter;

use crate::prelude::*;

pub(super) struct DeviceReader {
    device: Arc<dyn BlockDevice>,
}

impl DeviceReader {
    pub(super) fn new(device: Arc<dyn BlockDevice>) -> Self {
        Self { device }
    }

    fn read_segment(&self, offset: u64, len: usize) -> Option<(BioSegment, usize)> {
        let offset = usize::try_from(offset).ok()?;
        let end = offset.checked_add(len)?;
        let first = offset / BLOCK_SIZE;
        let last = end.div_ceil(BLOCK_SIZE);
        let nblocks = last.checked_sub(first)?;
        if nblocks == 0 { return None; }
        let segment = BioSegment::alloc(nblocks, BioDirection::FromDevice).ok()?;
        let status = self.device.read_blocks(Bid::new(first as u64), vec![segment.clone()]).ok()?;
        if status != BioStatus::Complete { return None; }
        Some((segment, offset - first * BLOCK_SIZE))
    }

    pub(super) fn recover(&self) -> Result<()> {
        if !self.device.supports_atomic_write(Sid::from_offset(SUPER_BLOCK_OFFSET), 2) {
            return Err(errno!(EOPNOTSUPP, "device cannot atomically replace the ext4 superblock"));
        }
        recover_internal_journal(self).map_err(|error| {
            error!("ext4: journal recovery failed: {error}");
            errno!(EIO, "ext4 journal recovery failed")
        })?;
        Ok(())
    }
}

impl BlockReader for DeviceReader {
    fn read_at(&self, offset: u64, len: usize) -> Option<Vec<u8>> {
        usize::try_from(offset).ok()?.checked_add(len)?;
        let mut buffer = Vec::new();
        buffer.try_reserve_exact(len).ok()?;
        buffer.resize(len, 0);
        self.read_into(offset, &mut buffer)?;
        Some(buffer)
    }

    fn read_into(&self, offset: u64, buffer: &mut [u8]) -> Option<()> {
        let len = buffer.len();
        usize::try_from(offset).ok()?.checked_add(len)?;
        if len == 0 {
            return Some(());
        }
        let (segment, inner) = self.read_segment(offset, len)?;
        let mut reader = segment.reader().ok()?;
        reader.skip(inner);
        if reader.read(&mut VmWriter::from(buffer)) != len {
            return None;
        }

        Some(())
    }

    fn read_windows(&self, offset: u64, len: usize, windows: &[core::ops::Range<usize>]) -> Option<Vec<Vec<u8>>> {
        usize::try_from(offset).ok()?.checked_add(len)?;
        if windows.iter().any(|window| window.start > window.end || window.end > len) { return None; }
        if len == 0 { return Some(windows.iter().map(|_| Vec::new()).collect()); }
        let (segment, inner) = self.read_segment(offset, len)?;
        let mut result = Vec::with_capacity(windows.len());
        for window in windows {
            let mut bytes = vec![0; window.len()];
            let mut reader = segment.reader().ok()?;
            reader.skip(inner.checked_add(window.start)?);
            if reader.read(&mut VmWriter::from(bytes.as_mut_slice())) != bytes.len() { return None; }
            result.push(bytes);
        }
        Some(result)
    }
}

impl BlockWriter for DeviceReader {
    fn write_at(&self, offset: u64, data: &[u8]) -> Option<()> {
        let offset = usize::try_from(offset).ok()?;
        let end = offset.checked_add(data.len())?;
        if data.is_empty() {
            return Some(());
        }
        let first = offset / BLOCK_SIZE;
        let last = end.div_ceil(BLOCK_SIZE);
        let nblocks = last.checked_sub(first)?;

        let inner = offset - first * BLOCK_SIZE;
        let total = nblocks * BLOCK_SIZE;
        let mut buffer;
        let payload = if inner == 0 && data.len() == total {
            data
        } else {
            buffer = self.read_at(first as u64 * BLOCK_SIZE as u64, total)?;
            buffer.get_mut(inner..inner.checked_add(data.len())?)?.copy_from_slice(data);
            buffer.as_slice()
        };

        let segment = BioSegment::alloc(nblocks, BioDirection::ToDevice).ok()?;
        {
            let mut writer = segment.writer().ok()?;
            let mut reader = VmReader::from(payload).to_fallible();
            writer.write_fallible(&mut reader).ok()?;
        }
        let status = self
            .device
            .write_blocks(Bid::new(first as u64), vec![segment])
            .ok()?;
        if status != BioStatus::Complete {
            return None;
        }
        Some(())
    }
}

impl ReplayDevice for DeviceReader {
    fn flush(&self) -> Option<()> {
        (self.device.sync().ok()? == BioStatus::Complete).then_some(())
    }

    fn write_checkpoint_sector(&self, offset: u64, sector: &[u8; SECTOR_SIZE]) -> Option<()> {
        let offset = usize::try_from(offset).ok()?;
        self.device.write_atomic(offset, sector).ok()
    }
}

impl RecoveryDevice for DeviceReader {
    fn write_recovered_superblock(&self, data: &[u8; 1024]) -> Option<()> {
        self.device.write_atomic(SUPER_BLOCK_OFFSET, data).ok()
    }
}
