// SPDX-License-Identifier: MPL-2.0

use aster_util::printer::VmPrinter;

use crate::{
    fs::{
        file::{InodeType, mkmod},
        procfs::{ProcDir, StaticEntry, template::{ProcDirOps, ProcFile, ProcFileOps, ReaddirEntry, read_i32_from,
            listed_entries_from_table, lookup_child_from_table, visit_listed_entries}},
        vfs::{inode::Inode, notify::inotify::{max_queued_events, set_max_queued_events}},
    },
    prelude::*,
};

pub(super) struct InotifyDirOps;

impl InotifyDirOps {
    pub(super) fn new_inode(parent: Weak<dyn Inode>) -> Arc<dyn Inode> {
        ProcDir::new(Self, parent, mkmod!(a+rx))
    }

    const ENTRIES: &'static [StaticEntry] = &[("max_queued_events", InodeType::File, MaxQueuedEvents::new_inode)];
}

impl ProcDirOps for InotifyDirOps {
    fn lookup_child(&self, dir: &ProcDir<Self>, name: &str) -> Result<Arc<dyn Inode>> {
        lookup_child_from_table(name, Self::ENTRIES, |f| (f)(dir.this_weak().clone()))
            .ok_or_else(|| errno!(ENOENT, "the file does not exist"))
    }

    fn visit_entries_from_offset<'a, F>(&'a self, offset: usize, visit_fn: F) -> Result<()>
    where F: FnMut(ReaddirEntry<'a>) -> Result<()> {
        visit_listed_entries(offset, listed_entries_from_table(Self::ENTRIES), visit_fn)
    }
}

struct MaxQueuedEvents;

impl MaxQueuedEvents {
    fn new_inode(parent: Weak<dyn Inode>) -> Arc<dyn Inode> {
        ProcFile::new(Self, parent, mkmod!(a+r, u+w))
    }
}

impl ProcFileOps for MaxQueuedEvents {
    fn read_at(&self, offset: usize, writer: &mut VmWriter) -> Result<usize> {
        let mut printer = VmPrinter::new_skip(writer, offset);
        writeln!(printer, "{}", max_queued_events())?;
        Ok(printer.bytes_written())
    }

    fn write_at(&self, _offset: usize, reader: &mut VmReader) -> Result<usize> {
        let (value, read_bytes) = read_i32_from(reader)?;
        let limit = u32::try_from(value).map_err(|_| errno!(EINVAL, "the queue limit must be nonnegative"))?;
        set_max_queued_events(limit);
        Ok(read_bytes)
    }
}
