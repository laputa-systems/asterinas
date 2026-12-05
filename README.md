# bctl Asterinas scratch, archived 2026-12-05

Loose scratch from threadripper:~/repos/bctl/.work/asterinas-* when the bctl
Asterinas campaign (paused 2026-11-22, BCTL-85 to 88 and 96) gave up its local
checkouts. The feature branches were already pushed and are not repeated here:
feat/bctl-as1-seccomp, feat/bctl-as2-pidns (local ship2-ship5 are its
ancestors), feat/bctl-as2-userns and feat/bctl-as3-ipc.

- as2-pid-untracked/, as2-user-untracked/: untracked build, lint and QEMU
  logs from the AS2 checkouts.
- as3-ipc-spike/: the AS3 harness (run-matrix.sh, diag-boot.sh), build and
  lint logs, matrix results and runs.
- spike-*/: the original spike's guest init and probe sources, probe hashes,
  Firecracker VM configs, logs and runs.

Files of 5 MiB or more (disk images, built probes) are regenerable and are
listed in OMITTED-large-files.txt instead.
