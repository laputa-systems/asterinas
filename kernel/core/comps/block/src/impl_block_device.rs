// SPDX-License-Identifier: MPL-2.0

use align_ext::AlignExt;
use io_util::batch::IoBatch;
use ostd::mm::{VmIo, VmReader, VmWriter};

use super::{
    BLOCK_SIZE, BlockDevice, SECTOR_SIZE,
    bio::{Bio, BioCompleteFn, BioEnqueueError, BioSegment, BioStatus, BioType},
    id::{Bid, Sid},
};
use crate::{
    bio::{BioDirection, is_sector_aligned},
    prelude::*,
};

/// Implements several commonly used APIs for the block device to conveniently
/// read and write block(s).
impl dyn BlockDevice {
    /// Replaces a sector-aligned range in one power-fail-atomic write.
    ///
    /// # Errors
    /// Returns an error when the device cannot guarantee atomicity for the range,
    /// or when the write fails. Flush separately to make a successful write durable.
    pub fn write_atomic(&self, offset: usize, data: &[u8]) -> ostd::Result<()> {
        if data.is_empty() || !is_sector_aligned(offset) || !is_sector_aligned(data.len()) {
            return Err(ostd::Error::InvalidArgs);
        }
        let end = offset.checked_add(data.len()).ok_or(ostd::Error::Overflow)?;
        let start = Sid::from_offset(offset);
        let sectors = (data.len() / SECTOR_SIZE) as u64;
        if end / SECTOR_SIZE > self.metadata().nr_sectors || !self.supports_atomic_write(start, sectors) {
            return Err(ostd::Error::InvalidArgs);
        }
        let segment = alloc_write_segment(offset, data.len())?;
        segment.write(0, &mut VmReader::from(data).to_fallible())?;
        let bio = Bio::new(BioType::Write, start, vec![segment], None).without_merging();
        if bio.submit_and_wait(self)? != BioStatus::Complete {
            return Err(ostd::Error::IoError);
        }
        Ok(())
    }

    /// Synchronously reads contiguous blocks starting from the `bid`.
    pub fn read_blocks(
        &self,
        bid: Bid,
        bio_segments: Vec<BioSegment>,
    ) -> Result<BioStatus, BioEnqueueError> {
        self.submit_bounded(BioType::Read, Sid::from(bid), bio_segments)
    }

    /// Asynchronously reads contiguous blocks into multiple memory segments.
    pub fn read_blocks_async(
        &self,
        bid: Bid,
        bio_segments: Vec<BioSegment>,
        complete_fn: Option<BioCompleteFn>,
        io_batch: &mut IoBatch,
    ) -> Result<(), BioEnqueueError> {
        let bio = Bio::new(BioType::Read, Sid::from(bid), bio_segments, complete_fn);
        bio.submit(self, io_batch)
    }

    /// Synchronously writes contiguous blocks starting from the `bid`.
    pub fn write_blocks(
        &self,
        bid: Bid,
        bio_segments: Vec<BioSegment>,
    ) -> Result<BioStatus, BioEnqueueError> {
        self.submit_bounded(BioType::Write, Sid::from(bid), bio_segments)
    }

    /// Asynchronously writes contiguous blocks starting from the `bid`.
    pub fn write_blocks_async(
        &self,
        bid: Bid,
        bio_segments: Vec<BioSegment>,
        complete_fn: Option<BioCompleteFn>,
        io_batch: &mut IoBatch,
    ) -> Result<(), BioEnqueueError> {
        let bio = Bio::new(BioType::Write, Sid::from(bid), bio_segments, complete_fn);
        bio.submit(self, io_batch)
    }

    /// Issues a sync request
    pub fn sync(&self) -> Result<BioStatus, BioEnqueueError> {
        let bio = Bio::new(BioType::Flush, Sid::from(Bid::from_offset(0)), vec![], None);
        let status = bio.submit_and_wait(self)?;
        Ok(status)
    }

    fn submit_bounded(
        &self,
        operation: BioType,
        mut start: Sid,
        segments: Vec<BioSegment>,
    ) -> Result<BioStatus, BioEnqueueError> {
        let limit = self.metadata().max_nr_segments_per_bio.max(1);
        if segments.len() <= limit {
            return Bio::new(operation, start, segments, None).submit_and_wait(self);
        }

        let mut segments = segments.into_iter();
        loop {
            let chunk: Vec<_> = segments.by_ref().take(limit).collect();
            if chunk.is_empty() {
                return Ok(BioStatus::Complete);
            }
            let bio = Bio::new(operation, start, chunk, None);
            start = bio.sid_range().end;
            let status = bio.submit_and_wait(self)?;
            if status != BioStatus::Complete {
                return Ok(status);
            }
        }
    }
}

impl VmIo for dyn BlockDevice {
    /// Reads consecutive bytes of several sectors in size.
    fn read(&self, offset: usize, writer: &mut VmWriter) -> ostd::Result<()> {
        let read_len = writer.avail();
        if read_len == 0 {
            return Ok(());
        }

        let request_end = offset.checked_add(read_len).ok_or(ostd::Error::Overflow)?;
        let device_size = self.metadata().nr_sectors * SECTOR_SIZE;
        if request_end > device_size {
            return Err(ostd::Error::InvalidArgs);
        }

        let aligned_offset = offset.align_down(SECTOR_SIZE);
        let aligned_end = request_end.align_up(SECTOR_SIZE);
        let aligned_len = aligned_end - aligned_offset;

        let (bio, bio_segment) = {
            let num_blocks = {
                let first = Bid::from_offset(aligned_offset).to_raw();
                let last = Bid::from_offset(aligned_end - 1).to_raw();
                (last - first + 1) as usize
            };
            let bio_segment = BioSegment::alloc_inner(
                num_blocks,
                aligned_offset % BLOCK_SIZE,
                aligned_len,
                BioDirection::FromDevice,
            )?;

            (
                Bio::new(
                    BioType::Read,
                    Sid::from_offset(aligned_offset),
                    vec![bio_segment.clone()],
                    None,
                ),
                bio_segment,
            )
        };

        let status = bio.submit_and_wait(self)?;
        match status {
            BioStatus::Complete => {
                let segment_offset = offset - aligned_offset;
                bio_segment.read(segment_offset, writer)?;

                Ok(())
            }
            _ => Err(ostd::Error::IoError),
        }
    }

    /// Writes consecutive bytes of several sectors in size.
    fn write(&self, offset: usize, reader: &mut VmReader) -> ostd::Result<()> {
        let write_len = reader.remain();
        if write_len == 0 {
            return Ok(());
        }

        let request_end = offset.checked_add(write_len).ok_or(ostd::Error::Overflow)?;
        let device_size = self.metadata().nr_sectors * SECTOR_SIZE;
        if request_end > device_size {
            return Err(ostd::Error::InvalidArgs);
        }

        let aligned_offset = offset.align_down(SECTOR_SIZE);
        let aligned_end = request_end.align_up(SECTOR_SIZE);

        // If the write range is not sector-aligned, preserve the bytes in the
        // surrounding sectors that are outside the user-requested range.
        // The request is split into at most three segments: a read-modify-write
        // first sector, sector-aligned middle sectors written directly from the
        // reader, and a read-modify-write last sector. Each segment consumes
        // only the bytes that belong to it so later segments see the remaining
        // input bytes.

        let need_read_first_sector = !is_sector_aligned(offset);
        let mut middle_sector_offset = aligned_offset;
        let last_sector_offset = (request_end - 1).align_down(SECTOR_SIZE);
        let need_read_last_sector = {
            let is_last_sector_aligned = is_sector_aligned(request_end);
            let is_the_same_sector = last_sector_offset == aligned_offset;
            !(is_last_sector_aligned || need_read_first_sector && is_the_same_sector)
        };
        let middle_end = if need_read_last_sector {
            last_sector_offset
        } else {
            aligned_end
        };

        let mut bio_segments = Vec::new();

        if need_read_first_sector {
            let first_segment = self.read_sector_for_write(aligned_offset)?;
            let first_segment_offset = offset - aligned_offset;
            let first_write_len = (SECTOR_SIZE - first_segment_offset).min(write_len);
            let mut first_reader = reader.clone();
            first_reader.limit(first_write_len);
            first_segment.write(first_segment_offset, &mut first_reader)?;
            reader.skip(first_write_len);
            bio_segments.push(first_segment);
            middle_sector_offset += SECTOR_SIZE;
        }
        if middle_sector_offset < middle_end {
            let middle_len = middle_end - middle_sector_offset;
            let middle_segment = alloc_write_segment(middle_sector_offset, middle_len)?;
            let mut middle_reader = reader.clone();
            middle_reader.limit(middle_len);
            middle_segment.write(0, &mut middle_reader)?;
            reader.skip(middle_len);
            bio_segments.push(middle_segment);
        }
        if need_read_last_sector {
            let last_segment = self.read_sector_for_write(last_sector_offset)?;
            last_segment.write(0, reader)?;
            bio_segments.push(last_segment);
        }
        debug_assert!(!reader.has_remain());

        let status = self.submit_bounded(
            BioType::Write,
            Sid::from_offset(aligned_offset),
            bio_segments,
        )?;
        match status {
            BioStatus::Complete => Ok(()),
            _ => Err(ostd::Error::IoError),
        }
    }
}

impl dyn BlockDevice {
    /// Asynchronously writes consecutive bytes of several sectors in size.
    pub fn write_bytes_async(
        &self,
        offset: usize,
        buf: &[u8],
        io_batch: &mut IoBatch,
    ) -> ostd::Result<()> {
        let write_len = buf.len();
        if !is_sector_aligned(offset) || !is_sector_aligned(write_len) {
            return Err(ostd::Error::InvalidArgs);
        }
        if write_len == 0 {
            return Ok(());
        }

        let bio = {
            let num_blocks = {
                let first = Bid::from_offset(offset).to_raw();
                let last = Bid::from_offset(offset + write_len - 1).to_raw();
                (last - first + 1) as usize
            };
            let bio_segment = BioSegment::alloc_inner(
                num_blocks,
                offset % BLOCK_SIZE,
                write_len,
                BioDirection::ToDevice,
            )?;
            bio_segment.write(0, &mut VmReader::from(buf).to_fallible())?;
            Bio::new(
                BioType::Write,
                Sid::from_offset(offset),
                vec![bio_segment],
                None,
            )
        };

        bio.submit(self, io_batch)?;
        Ok(())
    }

    fn read_sector_for_write(&self, sector_offset: usize) -> ostd::Result<BioSegment> {
        // The segment will be submitted by the later write bio, so keep it writable
        // from the CPU side and read the preserved sector directly into it.
        let write_segment = alloc_write_segment(sector_offset, SECTOR_SIZE)?;
        let read_bio = Bio::new(
            BioType::Read,
            Sid::from_offset(sector_offset),
            vec![write_segment.clone()],
            None,
        );
        if read_bio.submit_and_wait(self)? != BioStatus::Complete {
            return Err(ostd::Error::IoError);
        }

        Ok(write_segment)
    }
}

fn alloc_write_segment(offset: usize, len: usize) -> ostd::Result<BioSegment> {
    let num_blocks = {
        let first = Bid::from_offset(offset).to_raw();
        let last = Bid::from_offset(offset + len - 1).to_raw();
        (last - first + 1) as usize
    };

    BioSegment::alloc_inner(num_blocks, offset % BLOCK_SIZE, len, BioDirection::ToDevice)
}

pub(super) fn general_complete_fn(
    bio_type: BioType,
    bio_status: BioStatus,
    complete_fn: Option<BioCompleteFn>,
) {
    if bio_status != BioStatus::Complete {
        ostd::error!(
            "failed to do {:?} on the device with error status: {:?}",
            bio_type,
            bio_status
        );
    }
    if let Some(complete_fn) = complete_fn {
        complete_fn(bio_status);
    }
}

#[cfg(ktest)]
mod tests {
    use core::ops::Range;

    use device_id::DeviceId;
    use ostd::{prelude::ktest, sync::Mutex};

    use super::*;
    use crate::{BlockDeviceMeta, bio::SubmittedBio};

    #[derive(Debug)]
    struct LimitedDisk(Mutex<Vec<Range<Sid>>>);

    impl BlockDevice for LimitedDisk {
        fn enqueue(&self, bio: SubmittedBio) -> Result<(), BioEnqueueError> {
            if bio.segments().len() > 2 {
                return Err(BioEnqueueError::TooBig);
            }
            self.0.lock().push(bio.sid_range().clone());
            bio.complete(BioStatus::Complete);
            Ok(())
        }

        fn metadata(&self) -> BlockDeviceMeta {
            BlockDeviceMeta { max_nr_segments_per_bio: 2, nr_sectors: 64 }
        }

        fn name(&self) -> &str {
            "limited-disk"
        }

        fn id(&self) -> DeviceId {
            DeviceId::null()
        }
    }

    #[ktest]
    fn writes_split_into_consecutive_requests_that_fit_the_device() {
        let disk = LimitedDisk(Mutex::new(Vec::new()));
        let device: &dyn BlockDevice = &disk;
        let segments = (0..5).map(|_| BioSegment::alloc(1, BioDirection::ToDevice).unwrap()).collect();
        assert_eq!(device.write_blocks(Bid::new(0), segments), Ok(BioStatus::Complete));
        let sectors_per_block = (BLOCK_SIZE / SECTOR_SIZE) as u64;
        let sid = |block| Sid::new(block * sectors_per_block);
        assert_eq!(*disk.0.lock(), [sid(0)..sid(2), sid(2)..sid(4), sid(4)..sid(5)]);
    }
}
