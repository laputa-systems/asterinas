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
        for (index, (inode, lock, waiting)) in locks.iter().enumerate() {
            let metadata = inode.metadata()?;
            write_lock(&mut printer, index + 1, LockState::Held, &metadata, lock)?;
            for waiter in waiting {
                write_lock(&mut printer, index + 1, LockState::Waiting, &metadata, waiter)?;
            }
        }
        Ok(printer.bytes_written())
    }
}

enum LockState {
    Held,
    Waiting,
}

fn write_lock(
    printer: &mut VmPrinter,
    index: usize,
    state: LockState,
    metadata: &crate::fs::vfs::inode::Metadata,
    lock: &Lock,
) -> Result<()> {
    let (kind, mode, pid, start, end) = match lock {
        Lock::Range { ofd, pid, type_, start, end } => (
            if ofd.is_open_file() { "OFDLCK" } else { "POSIX" },
            match type_ {
                RangeLockType::ReadLock => "READ",
                RangeLockType::WriteLock => "WRITE",
                RangeLockType::Unlock => return Ok(()),
            },
            *pid as i32, *start, *end,
        ),
        Lock::Flock { pid, type_ } => (
            "FLOCK",
            match type_ {
                FlockType::SharedLock => "READ",
                FlockType::ExclusiveLock => "WRITE",
            },
            *pid as i32, 0, OFFSET_MAX,
        ),
    };
    let device = metadata.container_dev_id;
    let arrow = match state { LockState::Held => "", LockState::Waiting => " ->" };
    write!(printer, "{}:{} {}  ADVISORY  {} {} {:02x}:{:02x}:{} {} ",
        index, arrow, kind, mode, pid, device.major().get(), device.minor().get(), metadata.ino, start)?;
    if end == OFFSET_MAX {
        writeln!(printer, "EOF")?;
    } else {
        writeln!(printer, "{}", end - 1)?;
    }
    Ok(())
}
