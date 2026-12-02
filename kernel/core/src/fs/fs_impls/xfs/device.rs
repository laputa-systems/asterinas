// SPDX-License-Identifier: MPL-2.0

use aster_block::{
    BLOCK_SIZE, BlockDevice,
    bio::{BioDirection, BioSegment, BioStatus},
    id::Bid,
};
use aster_xfs::BlockReader;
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
