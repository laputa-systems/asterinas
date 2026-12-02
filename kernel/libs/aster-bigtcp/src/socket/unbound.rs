// SPDX-License-Identifier: MPL-2.0

use alloc::{boxed::Box, vec::Vec};

pub(super) type RawTcpSocket = smoltcp::socket::tcp::Socket<'static>;

pub(super) fn new_tcp_socket(recv_len: usize, send_len: usize) -> Option<Box<RawTcpSocket>> {
    let raw_tcp_socket = {
        let shift = (usize::BITS as usize - recv_len.leading_zeros() as usize).saturating_sub(16);
        let recv_storage_len = recv_len.checked_add((1usize << shift) - 1)?;
        if recv_storage_len > 1 << 30 { return None; }
        let mut rx = Vec::new();
        rx.try_reserve_exact(recv_storage_len).ok()?;
        rx.resize(recv_storage_len, 0);
        let mut tx = Vec::new();
        tx.try_reserve_exact(send_len).ok()?;
        tx.resize(send_len, 0);
        let rx_buffer = smoltcp::socket::tcp::SocketBuffer::new(rx);
        let tx_buffer = smoltcp::socket::tcp::SocketBuffer::new(tx);
        let mut socket = RawTcpSocket::new(rx_buffer, tx_buffer);
        socket.set_recv_buffer(recv_len, Vec::new());
        socket.set_tsval_generator(Some(|| ostd::timer::Jiffies::elapsed().as_duration().as_millis() as u32));
        socket
    };
    Some(Box::new(raw_tcp_socket))
}

// TCP socket buffer sizes:
//
// According to
// <https://github.com/torvalds/linux/blob/9852d85ec9d492ebef56dc5f229416c925758edc/include/net/sock.h#L2798-L2806>
// and
// <https://github.com/torvalds/linux/blob/9852d85ec9d492ebef56dc5f229416c925758edc/net/core/sock.c#L286-L287>,
// it seems that the socket buffer should be 256 packets * 256 bytes/packet = 65536 bytes by
// default. However, the loopback MTU is also 65536 bytes, and having the same size for the socket
// buffer and the MTU will cause the implementation of Nagle's algorithm in smoltcp to behave
// abnormally (see <https://github.com/asterinas/asterinas/pull/1396>). So the socket buffer size
// is increased from 64K to 128K.
//
// TODO: Consider allowing user programs to set the socket buffer length via `setsockopt` system calls.
pub const TCP_RECV_BUF_LEN: usize = 65536 * 2;
pub const TCP_SEND_BUF_LEN: usize = 65536 * 2;
/// Maximum storage needed to round a scaled TCP receive window.
pub const TCP_WINDOW_ROUNDING_RESERVE: usize = (1 << 14) - 1;

// UDP socket buffer sizes:
pub const UDP_SEND_PAYLOAD_LEN: usize = 65536;
pub const UDP_RECV_PAYLOAD_LEN: usize = 65536;
pub(crate) const UDP_METADATA_LEN: usize = 256;
