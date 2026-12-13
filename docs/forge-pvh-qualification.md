# Opt-in Forge PVH qualification: source and retained evidence

This review combines the original, byte-preserved verification scripts and
evidence. It does not change the default build, create CI jobs or report a
new guest run.

| Track | What is available here |
|---|---|
| [Source-only OSDK and init bootstrap](forge-pvh-osdk-source-bootstrap.md) | Rebuild the exact host executable from the pinned Asterinas source and a source-only registry cache; regenerate the two tiny initramfs inputs and verify the actual OSDK-generated configuration and three Rustc command vectors. Stops before alloc codegen. |
| [Native core/alloc guest and runtime](forge-pvh-native-pair-opt0.md) | Historical guest link, provider closure and paired TCG receipt. The [offline link replay](../test/qualification/forge-pvh-native-pair-opt0-replay.sh) needs the exact retained link capsule, mounted diagnostic sysroot and reviewed runtime objects. The capsule is not part of this source tree. |
| [Released XSH guest consumer](forge-pvh-xsh-consumer.md) | Historical startup, SQLite and missing-init observations against three pinned kernels. The public fixture can repack the pinned release, but a boot replay additionally needs the respective exact retained kernel images. Those images are not part of this source tree. |

The clean source OSDK/bootstrap target needs neither historical guest
capsule nor historical kernel binaries. It does not recreate either of
them or qualify a hosted end-to-end run. Released static XSH is not the
separate Crabc-linked XSH gate. No KVM, Firecracker, release readiness or
default transition follows from this review.

Integration parents: paired runner/audit/replay
`f4fa43da459f4c2cb4d7fbbff5cf786edbb049b7`, source bootstrap
`238ae82beb8edca4a51998e1892aa83ecbd8cf6a`, released XSH consumer
`44e2c29fb2c4afccee82f51ce39e8d9679e26eb1`. Published diagnostic
guest source remains `0fb0860c0af7433a74af51f55e46dd0c69907b49`.
