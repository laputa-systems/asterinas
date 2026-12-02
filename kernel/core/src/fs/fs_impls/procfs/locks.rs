// SPDX-License-Identifier: MPL-2.0

use aster_util::printer::VmPrinter;

use crate::{
    fs::{
        file::{flock::FlockType, mkmod},
        procfs::template::{ProcFile, ProcFileOps},
        vfs::{
            inode::Inode,
            lock_registry::{self, Lock},
            range_lock::{OFFSET_MAX, RangeLockType},
        },
    },
    prelude::*,
};

pub(super) struct LocksFileOps;

impl LocksFileOps {
    pub(super) fn new_inode(parent: Weak<dyn Inode>) -> Arc<dyn Inode> {
        ProcFile::new(Self, parent, mkmod!(a+r))
    }
}

impl ProcFileOps for LocksFileOps {
    fn read_at(&self, offset: usize, writer: &mut VmWriter) -> Result<usize> {
        let viewer = current!();
        let locks = lock_registry::snapshot(viewer.active_pid_ns());
        let mut printer = VmPrinter::new_skip(writer, offset);
        for (index, (inode, lock)) in locks.iter().enumerate() {
            let (kind, mode, pid, start, end) = match lock {
                Lock::Range { pid, type_, start, end } => (
                    "POSIX",
                    match type_ { RangeLockType::ReadLock => "READ", RangeLockType::WriteLock => "WRITE", RangeLockType::Unlock => continue },
                    *pid, *start, *end,
                ),
                Lock::Flock { pid, type_ } => (
                    "FLOCK",
                    match type_ { FlockType::SharedLock => "READ", FlockType::ExclusiveLock => "WRITE" },
                    *pid, 0, OFFSET_MAX,
                ),
            };
            let metadata = inode.metadata()?;
            let device = metadata.container_dev_id;
            write!(printer, "{}: {}  ADVISORY  {} {} {:02x}:{:02x}:{} {} ",
                index + 1, kind, mode, pid, device.major().get(), device.minor().get(), metadata.ino, start)?;
            if end == OFFSET_MAX {
                writeln!(printer, "EOF")?;
            } else {
                writeln!(printer, "{}", end - 1)?;
            }
        }
        Ok(printer.bytes_written())
    }
}
