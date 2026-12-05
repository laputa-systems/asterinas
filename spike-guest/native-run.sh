#!/bin/sh
# native-run.sh -- run all groups natively on threadripper Linux, one log per group.
# Mirrors kernel/dev/test.sh fixture invocation (userns via `unshare -Ur`,
# pidns/netns/session_signal via `env`).
# Env overrides: PROBE_BUILD (mini_chromium build dir), RUN_OUT (log dir).
set -u
PB=${PROBE_BUILD:-/home/josh/repos/bctl/.work/asterinas-spike/probes/build/mini_chromium}
P=$PB
OUT=${RUN_OUT:-/home/josh/repos/bctl/.work/asterinas-spike/runs}
run_one() { echo "AST-RUN $1"; "$P/$1" 2>&1; echo "AST-RC $1 rc=$?"; }
{
echo "AST-GROUP g_process_cow START"
run_one fixtures/mprotect_cow; run_one fixtures/fork_ptes; run_one mini_chromium_raw; run_one mini_chromium
echo "AST-GROUP g_process_cow END"
} >$OUT/native-g_process_cow.log 2>&1 &
{
echo "AST-GROUP g_shared_mem START"
run_one fixtures/shmem_xproc; run_one mini_chromium
echo "AST-GROUP g_shared_mem END"
} >$OUT/native-g_shared_mem.log 2>&1 &
{
echo "AST-GROUP g_ipc START"
run_one fixtures/unix_socket_review; run_one fixtures/scm_rights; run_one fixtures/crashpad_cmsg; run_one fixtures/pipe_lifetime; run_one mini_chromium
echo "AST-GROUP g_ipc END"
} >$OUT/native-g_ipc.log 2>&1 &
{
echo "AST-GROUP g_futex_sync START"
run_one fixtures/futex_requeue_race; run_one fixtures/epoll_nested; run_one mini_chromium
echo "AST-GROUP g_futex_sync END"
} >$OUT/native-g_futex_sync.log 2>&1 &
wait
{
echo "AST-GROUP g_signals START"
echo "AST-RUN fixtures/session_signal (via env)"; env $P/fixtures/session_signal 2>&1; echo "AST-RC fixtures/session_signal rc=$?"; run_one mini_chromium
echo "AST-GROUP g_signals END"
} >$OUT/native-g_signals.log 2>&1 &
{
echo "AST-GROUP g_namespaces START"
echo "AST-RUN fixtures/userns (via unshare -Ur)"; unshare -Ur $P/fixtures/userns 2>&1; echo "AST-RC fixtures/userns rc=$?"; echo "AST-RUN fixtures/pidns (via env)"; env $P/fixtures/pidns 2>&1; echo "AST-RC fixtures/pidns rc=$?"; echo "AST-RUN fixtures/netns (via env)"; env $P/fixtures/netns 2>&1; echo "AST-RC fixtures/netns rc=$?"; run_one mini_chromium
echo "AST-GROUP g_namespaces END"
} >$OUT/native-g_namespaces.log 2>&1 &
{
echo "AST-GROUP g_seccomp START"
run_one fixtures/seccomp_policy; run_one fixtures/seccomp; run_one fixtures/seccomp_arch; run_one mini_chromium
echo "AST-GROUP g_seccomp END"
} >$OUT/native-g_seccomp.log 2>&1 &
{
echo "AST-GROUP g_membarrier START"
run_one mini_chromium
echo "AST-GROUP g_membarrier END"
} >$OUT/native-g_membarrier.log 2>&1 &
{
echo "AST-GROUP g_prctl START"
run_one fixtures/errno_parity; run_one mini_chromium
echo "AST-GROUP g_prctl END"
} >$OUT/native-g_prctl.log 2>&1 &
wait
echo native runs done
