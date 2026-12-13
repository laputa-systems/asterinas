# Exact native core → alloc witness (testing)

The already-observed single-crate result and how to capture are in
[the previous checkpoint](forge-pvh-core-alloc-frontier.md).
The new cold OSDK capture recorded these exact NUL-delimited command hashes:

- core: a4206872de7c829f95aa5f855f8d92bc5162b83a6debc468f7db22f22e8bbf04
- alloc: 5a820f99e6c99c91ce6d0052e6b8b9c6ec80491aaedc40c541f9d62416d98cca
- compiler_builtins (metadata control only): d9ed689e39209f1c6d0731889295e0f33848e631339490673fb762ca1a5996c2

The local test used the exact integrated Forge d3fd647 backend SHA-256
6e2e2933ee9f9df7cbc2df23570e0d97a85478ba3f1c6bca174761f8ee555dbb.
The replay script preserves the captured source/cwd and actual codegen flags.
It accepts only the exact rustc pin, exact argv hashes and exact plugin,
runs without a rustc wrapper, and accepts only the two explicit alloc
metadata dependencies. In the sandbox, mount both the original
`/mnt/cargo-target` and the stock `/work/tc09/lib/rustlib/x86_64-unknown-none/lib`
as empty temporary filesystems. Bind the chosen plugin at
`/mnt/plugin/librustc_codegen_forge.so`. Keep only the compiler-builtins
control metadata at `/mnt/control-metadata/libcompiler_builtins.rmeta`;
control object files must not appear in the Forge candidate link.

Independent replay with both stock library and cargo object directories masked
emitted the native core rlib SHA-256
28d50a021b9a91876852f8ce14090807a58094d00f5e6906a662c454f37cd804 and
metadata SHA-256 112c5e597fb034b6ea713ca1d8c8549b273e086dd669f04bd86c81499e8f895d.

The small witness combines actual CLI IPv4 parsing and replacement of malformed
UTF-8 with a heap allocation and observed deallocation, using POSIX Linux
syscalls only for process start/exit. It should prove code reached from both
archives, not merely their presence. Link attribution, reviewed native
runtime providers, baseline, wrong input and missing provider negatives are
required for a pass. This checkpoint publishes the exact capture and proposed
witness early; it does not record paired archive or executable acceptance.
