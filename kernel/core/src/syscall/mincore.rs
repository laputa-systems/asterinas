// SPDX-License-Identifier: MPL-2.0

use align_ext::AlignExt;
use ostd::{mm::VmIo, task::disable_preempt};

use super::SyscallReturn;
use crate::{
    fs::vfs::inode_ext::InodeExt,
    prelude::*,
    process::{UserNamespace, credentials::capabilities::CapSet},
    security::lsm::hooks as lsm_hooks,
    vm::vmar::{VMAR_CAP_ADDR, VmMapping},
};

fn may_observe(mapping: &VmMapping, ctx: &Context) -> bool {
    let Some(inode) = mapping.inode() else {
        return mapping.file().is_none();
    };
    let _ownership = inode.fs_lock_context_or_init().ownership_lock().lock();
    let Ok(metadata) = inode.metadata() else { return false; };
    let creds = ctx.posix_thread.credentials();
    let init_ns = UserNamespace::get_init_singleton();
    let capable = |cap| lsm_hooks::on_capable(lsm_hooks::CapableContext::new(
        init_ns.as_ref(), ctx.posix_thread, cap,
    )).is_ok();
    if metadata.uid == creds.fsuid() || capable(CapSet::FOWNER) || capable(CapSet::DAC_OVERRIDE) {
        return true;
    }
    match inode.access_acl() {
        Ok(Some(acl)) => acl.permits(creds.fsuid(), metadata.uid, metadata.gid,
            |gid| creds.has_group_for_fs_access(gid), 2),
        Ok(None) if creds.has_group_for_fs_access(metadata.gid) => metadata.mode.is_group_writable(),
        Ok(None) => metadata.mode.is_other_writable(),
        Err(_) => false,
    }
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
        {
            let guard = vmar.query(start..chunk_end);
            if !guard.is_fully_mapped() {
                return Err(errno!(ENOMEM, "the range contains unmapped pages"));
            }
            for mapping in guard.iter() {
                let observe = may_observe(mapping, ctx);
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
        }
        user_space.write_bytes(output, &bytes)?;
        output = output.checked_add(bytes.len()).ok_or_else(|| errno!(EFAULT, "invalid output range"))?;
        start = chunk_end;
    }
    Ok(SyscallReturn::Return(0))
}
