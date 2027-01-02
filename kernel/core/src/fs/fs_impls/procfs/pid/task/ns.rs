// SPDX-License-Identifier: MPL-2.0

use core::marker::PhantomData;

use crate::{
    fs::{
        cgroupfs::CgroupNamespace,
        file::{InodeType, mkmod},
        procfs::{
            pid::TidDirOps,
            template::{
                ListedEntry, ProcDir, ProcDirOps, ProcSym, ProcSymOps, ReaddirEntry,
                visit_listed_entries,
            },
        },
        pseudofs::NsCommonOps,
        vfs::{
            inode::{Inode, RevalidationPolicy, SymbolicLink},
            path::{MountNamespace, Path},
        },
    },
    ipc::IpcNamespace,
    net::{net_ns::NetNamespace, uts_ns::UtsNamespace},
    prelude::*,
    process::{
        NsProxy, PidNamespace, PidNsForChildren, PidNsState, UserNamespace,
        posix_thread::AsPosixThread,
    },
    thread::Thread,
};

/// Represents the inode at `/proc/[pid]/task/[tid]/ns` (and also `/proc/[pid]/ns`).
pub(super) struct NsDirOps {
    dir: TidDirOps,
}

impl NsDirOps {
    /// Creates a new directory inode for the `ns` directory.
    pub(super) fn new_inode(dir: &TidDirOps, parent: Weak<dyn Inode>) -> Arc<dyn Inode> {
        ProcDir::new(
            Self { dir: dir.clone() },
            parent,
            // Reference: <https://elixir.bootlin.com/linux/v6.18/source/fs/proc/base.c#L3321>
            mkmod!(u+r, a+x),
        )
    }
}

/// Namespace entries backed by the thread's [`NsProxy`].
#[derive(Clone, Copy)]
enum NsProxyEntry {
    /// The cgroup namespace.
    Cgroup,
    /// The IPC namespace.
    Ipc,
    /// The mount namespace.
    Mnt,
    Net,
    /// The UTS namespace.
    Uts,
}

impl NsProxyEntry {
    /// All supported `NsProxy`-backed namespace entries.
    const ALL: &[Self] = &[Self::Cgroup, Self::Ipc, Self::Mnt, Self::Net, Self::Uts];

    /// Returns the filename of this namespace entry under `/proc/[pid]/ns/`.
    fn as_str(self) -> &'static str {
        match self {
            Self::Cgroup => "cgroup",
            Self::Ipc => "ipc",
            Self::Mnt => "mnt",
            Self::Net => "net",
            Self::Uts => "uts",
        }
    }

    /// Parses a namespace entry name, returning `None` for unrecognized names.
    fn from_str(s: &str) -> Option<Self> {
        match s {
            "cgroup" => Some(Self::Cgroup),
            "ipc" => Some(Self::Ipc),
            "mnt" => Some(Self::Mnt),
            "net" => Some(Self::Net),
            "uts" => Some(Self::Uts),
            _ => None,
        }
    }

    /// Creates a symlink inode for this namespace entry.
    fn new_sym_inode(
        self,
        dir: &TidDirOps,
        ns_proxy: &NsProxy,
        parent: Weak<dyn Inode>,
    ) -> Arc<dyn Inode> {
        match self {
            Self::Cgroup => NsSymOps::<CgroupNamespace>::new_inode(
                dir.clone(),
                ns_proxy.cgroup_ns().get_path(),
                parent,
            ),
            Self::Ipc => NsSymOps::<IpcNamespace>::new_inode(
                dir.clone(),
                ns_proxy.ipc_ns().get_path(),
                parent,
            ),
            Self::Mnt => NsSymOps::<MountNamespace>::new_inode(
                dir.clone(),
                ns_proxy.mnt_ns().get_path(),
                parent,
            ),
            Self::Net => NsSymOps::<NetNamespace>::new_inode(
                dir.clone(),
                ns_proxy.net_ns().get_path(),
                parent,
            ),
            Self::Uts => NsSymOps::<UtsNamespace>::new_inode(
                dir.clone(),
                ns_proxy.uts_ns().get_path(),
                parent,
            ),
        }
    }
}

/// Extracts the cached namespace path from a `NsSymlink<T>` inode.
///
/// Returns `None` if the inode is not a known namespace symlink type.
fn cached_ns_path(inode: &dyn Inode) -> Option<&Path> {
    if let Some(sym) = inode.downcast_ref::<NsSymlink<CgroupNamespace>>() {
        return Some(&sym.inner().ns_path);
    }
    if let Some(sym) = inode.downcast_ref::<NsSymlink<IpcNamespace>>() {
        return Some(&sym.inner().ns_path);
    }
    if let Some(sym) = inode.downcast_ref::<NsSymlink<MountNamespace>>() {
        return Some(&sym.inner().ns_path);
    }
    if let Some(sym) = inode.downcast_ref::<NsSymlink<NetNamespace>>() {
        return Some(&sym.inner().ns_path);
    }
    if let Some(sym) = inode.downcast_ref::<NsSymlink<PidNamespace>>() {
        return Some(&sym.inner().ns_path);
    }
    if let Some(sym) = inode.downcast_ref::<NsSymlink<UserNamespace>>() {
        return Some(&sym.inner().ns_path);
    }
    if let Some(sym) = inode.downcast_ref::<NsSymlink<UtsNamespace>>() {
        return Some(&sym.inner().ns_path);
    }
    if let Some(sym) = inode.downcast_ref::<PidForChildrenSymlink>() {
        return Some(&sym.inner().ns_path);
    }
    // TODO: Support additional namespace types.
    None
}

/// Resolves the path that `/proc/[pid]/task/[tid]/ns/pid_for_children` (and also
/// `/proc/[pid]/ns/pid_for_children`) should point to.
///
/// This is the thread's active PID namespace, unless the thread has a pending
/// `pid_for_children` target that has already been materialized by its first child.
fn pid_for_children_path(dir: &TidDirOps) -> Result<Path> {
    let process = dir.process()?;
    if process.status().is_zombie() {
        return Err(errno!(
            ENOENT,
            "the thread has no pid-for-children namespace"
        ));
    }

    let Some(thread) = dir.thread() else {
        return Err(errno!(ENOENT, "the thread does not exist"));
    };
    let posix_thread = thread.as_posix_thread().unwrap();
    let pid_ns_for_children = posix_thread.pid_ns_for_children().lock().clone();

    match pid_ns_for_children {
        PidNsForChildren::SameAsActive => Ok(process.active_pid_ns().get_path()),
        PidNsForChildren::Target(pid_ns) => {
            if pid_ns.state() == PidNsState::PendingInit {
                return Err(errno!(
                    ENOENT,
                    "the pid-for-children namespace has not been materialized"
                ));
            }
            Ok(pid_ns.get_path())
        }
    }
}

impl ProcDirOps for NsDirOps {
    fn owner_thread(&self) -> Option<Arc<Thread>> {
        self.dir.thread()
    }

    fn lookup_child(&self, this_dir: &ProcDir<Self>, name: &str) -> Result<Arc<dyn Inode>> {
        if name == "pid" {
            let process = self.dir.process()?;
            return Ok(NsSymOps::<PidNamespace>::new_inode(
                self.dir.clone(),
                process.active_pid_ns().get_path(),
                this_dir.this_weak().clone(),
            ));
        }
        if name == "pid_for_children" {
            let current_path = pid_for_children_path(&self.dir)?;
            return Ok(PidForChildrenSymOps::new_inode(
                current_path,
                this_dir.this_weak().clone(),
            ));
        }
        if name == "user" {
            let process = self.dir.process()?;

            let user_ns = process.user_ns().lock().clone();
            return Ok(NsSymOps::<UserNamespace>::new_inode(
                self.dir.clone(),
                user_ns.get_path(),
                this_dir.this_weak().clone(),
            ));
        }

        // Validate the name and get the current namespace path.
        let entry = NsProxyEntry::from_str(name)
            .ok_or_else(|| errno!(ENOENT, "the file does not exist"))?;

        let Some(thread) = self.dir.thread() else {
            return Err(errno!(ESRCH, "the thread does not exist"));
        };

        let ns_proxy_guard = thread.as_posix_thread().unwrap().ns_proxy().lock();
        let ns_proxy = ns_proxy_guard
            .as_ref()
            .ok_or_else(|| errno!(ENOENT, "the thread has exited"))?;
        Ok(entry.new_sym_inode(&self.dir, ns_proxy, this_dir.this_weak().clone()))
    }

    fn visit_entries_from_offset<'a, F>(&'a self, offset: usize, visit_fn: F) -> Result<()>
    where
        F: FnMut(ReaddirEntry<'a>) -> Result<()>,
    {
        let Some(thread) = self.dir.thread() else {
            return Err(errno!(ENOENT, "the thread does not exist"));
        };

        let process_entries = match pid_for_children_path(&self.dir) {
            Ok(_) => ["pid", "pid_for_children", "user"].as_slice(),
            Err(_) => ["pid", "user"].as_slice(),
        };

        let has_ns_proxy = thread
            .as_posix_thread()
            .unwrap()
            .ns_proxy()
            .lock()
            .as_ref()
            .is_some();
        let ns_proxy_entries = has_ns_proxy
            .then_some(NsProxyEntry::ALL)
            .into_iter()
            .flat_map(|entries| {
                entries
                    .iter()
                    .map(|entry| ListedEntry::new(entry.as_str(), InodeType::SymLink))
            });

        let process_entries = process_entries
            .iter()
            .map(|name| ListedEntry::new(*name, InodeType::SymLink));

        visit_listed_entries(offset, ns_proxy_entries.chain(process_entries), visit_fn)
    }

    fn revalidation_policy(&self) -> RevalidationPolicy {
        // `pid_for_children` appears once a pending PID namespace gets its first process,
        // so absent entries need revalidation as well as existing ones.
        RevalidationPolicy::REVALIDATE_EXISTS | RevalidationPolicy::REVALIDATE_ABSENT
    }

    fn revalidate_absent(&self, name: &str) -> bool {
        name != "pid_for_children" || pid_for_children_path(&self.dir).is_err()
    }

    fn revalidate_exists(&self, _name: &str, child: &dyn Inode) -> bool {
        let Some(cached_path) = cached_ns_path(child) else {
            return false;
        };
        let Ok(process) = self.dir.process() else {
            return false;
        };

        if child.downcast_ref::<NsSymlink<PidNamespace>>().is_some() {
            return cached_path == &process.active_pid_ns().get_path();
        }

        if child.downcast_ref::<PidForChildrenSymlink>().is_some() {
            return pid_for_children_path(&self.dir)
                .map(|path| cached_path == &path)
                .unwrap_or(false);
        }

        if child.downcast_ref::<NsSymlink<UserNamespace>>().is_some() {
            let user_ns = process.user_ns().lock().clone();
            return cached_path == &user_ns.get_path();
        }

        let Some(thread) = self.dir.thread() else {
            return false;
        };
        let ns_proxy = thread.as_posix_thread().unwrap().ns_proxy().lock();
        let Some(ns_proxy) = ns_proxy.as_ref() else {
            return false;
        };

        if child.downcast_ref::<NsSymlink<CgroupNamespace>>().is_some() {
            return cached_path == &ns_proxy.cgroup_ns().get_path();
        }

        if child.downcast_ref::<NsSymlink<MountNamespace>>().is_some() {
            return cached_path == &ns_proxy.mnt_ns().get_path();
        }

        if child.downcast_ref::<NsSymlink<NetNamespace>>().is_some() {
            return cached_path == &ns_proxy.net_ns().get_path();
        }

        if child.downcast_ref::<NsSymlink<UtsNamespace>>().is_some() {
            return cached_path == &ns_proxy.uts_ns().get_path();
        }

        if child.downcast_ref::<NsSymlink<IpcNamespace>>().is_some() {
            return cached_path == &ns_proxy.ipc_ns().get_path();
        }

        // TODO: Support additional namespace types.
        false
    }
}

type NsSymlink<T> = ProcSym<NsSymOps<T>>;
type PidForChildrenSymlink = ProcSym<PidForChildrenSymOps>;

/// Represents the inode at `/proc/[pid]/task/[tid]/ns/<type>` (and also `/proc/[pid]/ns/<type>`).
struct NsSymOps<T: NsCommonOps> {
    dir: TidDirOps,
    ns_path: Path,
    phantom: PhantomData<T>,
}

impl<T: NsCommonOps> NsSymOps<T> {
    /// Creates a new symlink inode pointing to the given namespace.
    fn new_inode(dir: TidDirOps, ns_path: Path, parent: Weak<dyn Inode>) -> Arc<dyn Inode> {
        ProcSym::new(
            Self {
                dir,
                ns_path,
                phantom: PhantomData,
            },
            parent,
            // Reference: <https://elixir.bootlin.com/linux/v6.18/source/fs/proc/namespaces.c#L105>
            mkmod!(a+rwx),
        )
    }
}

impl<T: NsCommonOps> ProcSymOps for NsSymOps<T> {
    fn owner_thread(&self) -> Option<Arc<Thread>> {
        self.dir.thread()
    }

    fn read_link(&self) -> Result<SymbolicLink> {
        Ok(SymbolicLink::Path(self.ns_path.clone()))
    }
}

/// Represents the inode at `/proc/[pid]/task/[tid]/ns/pid_for_children`
/// (and also `/proc/[pid]/ns/pid_for_children`).
struct PidForChildrenSymOps {
    ns_path: Path,
}

impl PidForChildrenSymOps {
    fn new_inode(ns_path: Path, parent: Weak<dyn Inode>) -> Arc<dyn Inode> {
        ProcSym::new(
            Self { ns_path },
            parent,
            // Reference: <https://elixir.bootlin.com/linux/v6.18/source/fs/proc/namespaces.c#L105>
            mkmod!(a+rwx),
        )
    }
}

impl ProcSymOps for PidForChildrenSymOps {
    fn read_link(&self) -> Result<SymbolicLink> {
        Ok(SymbolicLink::Path(self.ns_path.clone()))
    }
}
