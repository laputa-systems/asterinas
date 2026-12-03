# Resume IPv6 Ethernet discovery

This branch is a parked draft. Do not integrate it as a completed LC-35 change.
The base is `7858a69939a4d`. The branch contains the solicitation and fixture
commits replayed onto that base, followed by unreviewed DAD, NDP, routing, and
router-advertisement changes.

## Established results

- Linux and an earlier candidate both completed the isolated scoped IPv6 UDP
  exchange. The peer validated an NS and UDP checksum, sent an NA, and echoed
  the payload. The guest verified the peer address and interface scope.
- A later candidate build passed the router-solicitation wire test and the
  duplicate link-local DAD test. The peer observed the actual NS and sent an NA.
- The latest successful NDP kernel build has SHA-256
  `72d2d9e00b5a8be445a9a1d4739744d662ae7d320ee8efb84588229e94632ced`.
  The router-advertisement changes added after that build are not in the binary.
- The tracked versions of the scoped UDP Linux and candidate tests were queued
  but canceled before either guest started. The earlier passing runs used the
  same packet exchange in a temporary wrapper.

## Remaining work

The router-advertisement parser and default-router lifetime work are unfinished
and unbuilt. SLAAC prefix assignment, prefix lifetimes, and prefix DAD are not
wired. The `netconfig.discovery` qualification has not passed on this branch.

The NDP draft does not implement neighbor reachability aging or IPv6
address-unreachable error reporting after resolution fails. Enhanced DAD does
not distinguish reflected probes using nonces. The multi-interface route keys
and the changed neighbor queue need paired multi-interface and IPv4 regression
coverage. IPv6 gateway forwarding needs a controlled off-link peer test.
The DAD generation, tap, router timer, lock ordering, and teardown changes need
an independent concurrency review. Run the project coding-standards gate and
complete its applicable checks before integration. `ty` and `ruff` were not
available on the host or the pinned builder during this session.

## Reproduce the scoped UDP exchange

Build the guest binary in the development environment:

```sh
zig cc -target x86_64-linux-musl -static -O2 -Wall -Wextra -Werror \
  test/initramfs/src/regression/network/ipv6_ethernet.c -o ipv6_ethernet
```

Start the peer on the host before starting a guest:

```sh
python3 test/initramfs/src/regression/network/fixtures/ipv6_ethernet_peer.py 39354
```

Connect one isolated NIC to the peer:

```text
-netdev socket,id=net0,connect=127.0.0.1:39354
-device virtio-net-pci,netdev=net0,mac=52:54:00:6c:06:01,disable-legacy=on
```

Include the binary in the guest initramfs and run `./ipv6_ethernet` as root.
Require both `IPV6_PEER_NEIGHBOR` and `IPV6_PEER_UDP_ECHO` from the peer and a
successful guest exit. Run Linux and the candidate with the same fixture.
Serialize standalone QEMU runs with `target/qualification/vm.lock`.

For advertisement lifetimes and prefix DAD, use
`test/initramfs/src/regression/network/router_advert_lifetime.c` and
`test/initramfs/src/regression/network/fixtures/router_advert_peer.py`.
Their isolated fixture commands are in commit `d50eb2376dd35`.
For the duplicate link-local probe, use `router_solicit --duplicate-linklocal`
and `fixtures/linklocal_dad_peer.py`; commands are in commit `affe6cb9d45ae`.
