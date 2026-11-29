// SPDX-License-Identifier: MPL-2.0

use aster_util::printer::VmPrinter;

use crate::{
    fs::{
        file::mkmod,
        procfs::template::{ProcFile, ProcFileOps, read_u64_from},
        vfs::inode::Inode,
    },
    prelude::*,
    process::{UserNamespace, credentials::capabilities::CapSet, posix_thread::AsPosixThread},
    security::{
        lsm::hooks as lsm_hooks,
        syslog::{dmesg_restrict, set_dmesg_restrict},
    },
};

/// Represents the inode at `/proc/sys/kernel/dmesg_restrict`.
pub(super) struct DmesgRestrictFileOps;

impl DmesgRestrictFileOps {
    pub(super) fn new_inode(parent: Weak<dyn Inode>) -> Arc<dyn Inode> {
        // Reference: <https://elixir.bootlin.com/linux/v6.16.5/source/kernel/printk/sysctl.c>
        ProcFile::new(Self, parent, mkmod!(a+r, u+w))
    }
}

impl ProcFileOps for DmesgRestrictFileOps {
    fn read_at(&self, offset: usize, writer: &mut VmWriter) -> Result<usize> {
        let mut printer = VmPrinter::new_skip(writer, offset);

        writeln!(printer, "{}", u8::from(dmesg_restrict()))?;

        Ok(printer.bytes_written())
    }

    fn write_at(&self, _offset: usize, reader: &mut VmReader) -> Result<usize> {
        lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
            UserNamespace::get_init_singleton().as_ref(),
            current_thread!().as_posix_thread().unwrap(),
            CapSet::SYS_ADMIN,
        ))?;

        let (value, read_bytes) = read_u64_from(reader)?;
        let restrict = match value {
            0 => false,
            1 => true,
            _ => return Err(errno!(EINVAL, "dmesg_restrict accepts only 0 or 1")),
        };
        set_dmesg_restrict(restrict);

        Ok(read_bytes)
    }
}
