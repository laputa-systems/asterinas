# Asterinas Fork Charter

**Keep trust small. Make Linux compatibility count.**

This fork is the kernel foundation for Laputa, bctl, and ctrs. Laputa owns the system experience; Asterinas owns the kernel guarantees those userspaces rely on. A useful kernel runs demanding, substantially unmodified workloads and behaves predictably when things go wrong.

- **Make additions to the kernel earn their privilege.** Preserve the framekernel boundary: keep the kernel in safe Rust and concentrate unsafe work in OSTD. Prefer a restartable userspace component when isolation, DMA, latency, and recovery make that a real improvement. Don't move code just to call the result a microkernel.
- **Follow Linux where software actually depends on it.** Let real consumers choose where to invest. Probe the contract against Linux, including errors, concurrent use, crashes, and recovery. Keep fixtures small enough to diagnose a failure; require a real workload before calling the gap closed. Don't teach Laputa to live with a kernel bug.
- **Prove the whole path without confusing the layers.** A boot marker doesn't qualify a browser sandbox or durable storage. Name the image, device model, and execution mode behind each receipt. Keep compiler and libc experiments separable from kernel qualification. Judge any fast-reboot path by whether the host can recover a failed update, not by boot time alone.

Read the [roadmap](roadmap.md) for scope, sequence, and qualification gates. This is the fork's part of the [Fleet Creed](https://github.com/laputa-systems/stuff/blob/main/docs/charter.md).
