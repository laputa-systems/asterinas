#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -e

./capability/ambient
./capability/capabilities
./capability/capset
./capability/execve
./capability/kill
./capability/reboot
./capability/setgroups
./capability/syslog
./capability/trusted_xattr

./lsm/module_selection
./lsm/yama

./namespace/cgroup_ns
./namespace/ipc_ns_sem
./namespace/mnt_ns
./namespace/pid_ns
./namespace/proc_nsfs
./namespace/setns
./namespace/unshare
./namespace/unshare_privilege
./namespace/user_ns

./seccomp/install
./seccomp/filter
./seccomp/trap
./seccomp/tsync
if [ "$(uname -m)" = "x86_64" ]; then
    ./seccomp/trace
fi
