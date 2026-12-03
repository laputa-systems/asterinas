// SPDX-License-Identifier: MPL-2.0

use super::{RawSocketOption, impl_raw_socket_option};
use crate::{net::socket::{ip::options::V6Only, options::SocketOption}, prelude::*};

pub(super) fn new_ipv6_option(name: i32) -> Result<Box<dyn RawSocketOption>> {
    match name {
        26 => Ok(Box::new(V6Only::new())),
        _ => Err(errno!(ENOPROTOOPT, "unsupported IPv6 option")),
    }
}

impl_raw_socket_option!(V6Only);
