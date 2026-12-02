# Ext2 file-advice observations

The bounded probe was built with `zig cc -target x86_64-linux-musl -O2 -static -Wall -Wextra -Werror test/qualification/probe/ext2-fadvise-init.c -o /tmp/lc31-fadvise-init`. Its SHA-256 was `43b9b0781fa0895fc08fe4a0071ea3db5f43c55bf5a1c77a7c130cfa12553703`. QEMU was 11.1.2 with TCG, q35, two vCPUs and a modern virtio block device.

Both guests used fresh clones of `adapter-disk.ext2` with SHA-256 `21bf9e9cdbbea1de81da6b23559821bc312585736b89cb1d49513ff2781cd2d4`. The source hash remained unchanged. The kernel and image were supplied to `run-ext2-fadvise-smoke.py` with `--kernel`, `--disk`, `--init`, `--qemu`, and a new `--work` directory; the runner retains the clone, initramfs and serial log.

| Kernel | fd errors | Partial range | To EOF | Mapped | Exit |
| --- | --- | --- | --- | --- | --- |
| Pinned Linux 6.18.65, SHA-256 `cb074fb7ab18f0fdc5801d78a7a9e3bac796c7f58d0981f354e9b4ccdfb1d10e` | 9,9,9 | 1,0,1 | 1,0,0 | 1,1,1 | 0 |
| Primary main at `bd0fbfa2eefdb`, kernel SHA-256 `d2bdc1801fc72f43c9be00d33d51e6d43a2cf09df368307186bd07e23c7181b1` | 0,22,22 | 1,1,1 | 1,1,1 | 1,1,1 | 2 |

The Asterinas kernel hash matches the primary checkout lock at `bd0fbfa2eefdb`; that row is the negative control. The test checks file contents and uses these observed residency and descriptor-error outcomes as assertions. Advice is discretionary, so these observations are a focused regression check for this pinned setup, not a claim about all Linux environments.

To run a candidate, invoke:

```sh
python3 test/qualification/probe/run-ext2-fadvise-smoke.py \
  --kernel /absolute/path/to/candidate-kernel \
  --disk /absolute/path/to/adapter-disk.ext2 \
  --init /tmp/lc31-fadvise-init \
  --qemu /absolute/path/to/qemu-system-x86_64 \
  --work /absolute/path/to/new-result-directory
```
