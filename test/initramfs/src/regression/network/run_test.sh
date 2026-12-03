#!/bin/sh

# SPDX-License-Identifier: MPL-2.0

set -eu

./tcp_server &
sleep 0.2
./tcp_client

./udp_ancillary

./udp_server &
sleep 0.2
./udp_client

./unix_server &
sleep 0.2
./unix_client

./broadcast_complex
./listen_backlog
./msg_peek
./msg_trunc
./privileged_ports
./send_buf_full
./recvmmsg
./sendmmsg
./socketpair
./socket_ioctl
./ethtool_link/ethtool_link
./ethtool_link/link_transition
./sockoption
./sockoption_short
./sockoption_unix
./tcp_accept_reset
./tcp_err
./tcp_poll
./tcp_reuseaddr
./tcp_wrapped_buffer_io
./tcp_buffer_options
./udp_broadcast
./udp_err
./udp_ipv6_dual_stack
./ipv6_address_config
./udp_icmp_error
./udp_length
./udp_tos
./unix_datagram_err
./unix_seqpacket_err
./unix_stream_err
./unix_dontwait
./unix_paged_buffer

./netlink_padding
./netlink_route
./netlink_sockoption
./proc_net_identity/proc_net_identity
./rtnl_err
./uevent_err
