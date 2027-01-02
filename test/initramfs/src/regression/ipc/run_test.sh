#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -eu

./futex/futex_requeue
./futex/futex_cmp_requeue
./futex/robust_futex

./pipe/pipe_err
./pipe/page_boundaries
./pipe/process_pipe_available
./pipe/short_rw
./pipe/close_wakeup
./pipe/resize
./pipe/tee

./sem/sem

./shm/posix_shm
