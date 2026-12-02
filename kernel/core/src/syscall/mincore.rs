// SPDX-License-Identifier: MPL-2.0

use align_ext::AlignExt;
use ostd::{mm::VmIo, task::disable_preempt};

use super::SyscallReturn;
use crate::{
    fs::{file::{FileLike, InodeType, Permission}, vfs::file_system::FsFlags},
    prelude::*,
    process::{Gid, Uid, credentials::capabilities::CapSet},
    security::lsm::hooks as lsm_hooks,
    vm::vmar::VMAR_CAP_ADDR,
};

fn may_observe(file: Option<&Arc<dyn FileLike>>, ctx: &Context) -> bool {
    let Some(file) = file else {
        return true;
    };
    let inode = file.path().inode();
    let Ok(metadata) = inode.metadata() else { return false; };
    let creds = ctx.posix_thread.credentials();
    let caller_ns = ctx.thread_local.borrow_user_ns();
    let capable = |cap| lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
        caller_ns.as_ref(), ctx.posix_thread, cap,
    )).is_ok();
    let uid_mapped = metadata.uid != Uid::INVALID && caller_ns.try_kuid_to_uid(metadata.uid).is_some();
    if metadata.uid == creds.fsuid() || (uid_mapped && capable(CapSet::FOWNER)) {
        return true;
    }
    if matches!(metadata.type_, InodeType::File | InodeType::Dir | InodeType::SymLink)
        && inode.fs().flags().contains(FsFlags::RDONLY)
    {
        return false;
    }
    let gid_mapped = metadata.gid != Gid::INVALID && caller_ns.try_kgid_to_gid(metadata.gid).is_some();
    if capable(CapSet::DAC_OVERRIDE) && (!uid_mapped || !gid_mapped) {
        return false;
    }
    inode.check_permission(Permission::MAY_WRITE).is_ok()
}

pub(super) fn sys_mincore(addr: Vaddr, len: usize, vec_addr: Vaddr, ctx: &Context) -> Result<SyscallReturn> {
    if !addr.is_multiple_of(PAGE_SIZE) {
        return Err(errno!(EINVAL, "the mapping address is not aligned"));
    }
    if VMAR_CAP_ADDR.checked_sub(addr).is_none_or(|gap| gap < len) {
        return Err(errno!(ENOMEM, "the mapping range is not in userspace"));
    }
    let pages = len / PAGE_SIZE + usize::from(!len.is_multiple_of(PAGE_SIZE));
    if VMAR_CAP_ADDR.checked_sub(vec_addr).is_none_or(|gap| gap < pages) {
        return Err(errno!(EFAULT, "the output range is not in userspace"));
    }
    let end = (addr + len).align_up(PAGE_SIZE);
    let mut start = addr;
    let mut output = vec_addr;
    let user_space = ctx.user_space();
    let vmar = user_space.vmar();
    while start < end {
        let chunk_end = end.min(start.saturating_add(PAGE_SIZE * 256));
        let mut bytes = vec![0u8; (chunk_end - start) / PAGE_SIZE];
        loop {
            let mappings = {
                let guard = vmar.query(start..chunk_end);
                if !guard.is_fully_mapped() {
                    return Err(errno!(ENOMEM, "the range contains unmapped pages"));
                }
                guard.iter().map(|mapping| {
                    (mapping.map_to_addr(), mapping.map_end(), mapping.file().cloned())
                }).collect::<Vec<_>>()
            };
            let permissions = mappings.iter()
                .map(|(_, _, file)| may_observe(file.as_ref(), ctx))
                .collect::<Vec<_>>();
            let guard = vmar.query(start..chunk_end);
            if !guard.is_fully_mapped() {
                return Err(errno!(ENOMEM, "the range contains unmapped pages"));
            }
            let unchanged = guard.iter().zip(&mappings).all(|(mapping, (first, last, file))| {
                mapping.map_to_addr() == *first && mapping.map_end() == *last
                    && match (mapping.file(), file) {
                        (Some(current), Some(previous)) => Arc::ptr_eq(current, previous),
                        (None, None) => true,
                        _ => false,
                    }
            }) && guard.iter().count() == mappings.len();
            if !unchanged {
                continue;
            }
            for (mapping, observe) in guard.iter().zip(permissions) {
                let first = start.max(mapping.map_to_addr());
                let last = chunk_end.min(mapping.map_end());
                for page in (first..last).step_by(PAGE_SIZE) {
                    let resident = if !observe {
                        true
                    } else {
                        let present = {
                            let preempt = disable_preempt();
                            let mut cursor = vmar.vm_space().cursor(&preempt, &(page..page + PAGE_SIZE))?;
                            cursor.query()?.1.is_some()
                        };
                        present || mapping.backing_page_resident(page)
                    };
                    bytes[(page - start) / PAGE_SIZE] = u8::from(resident);
                }
            }
            break;
        }
        user_space.write_bytes(output, &bytes)?;
        output = output.checked_add(bytes.len()).ok_or_else(|| errno!(EFAULT, "invalid output range"))?;
        start = chunk_end;
    }
    Ok(SyscallReturn::Return(0))
}
