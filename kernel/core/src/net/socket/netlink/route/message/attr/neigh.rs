// SPDX-License-Identifier: MPL-2.0

use core::net::Ipv4Addr;

use crate::{
    net::socket::netlink::message::{Attribute, CAttrHeader, ContinueAttrRead},
    prelude::*,
    util::MultiRead,
};

#[expect(clippy::upper_case_acronyms)]
#[repr(u16)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, TryFromInt)]
pub(crate) enum NeighAttrClass {
    UNSPEC = 0,
    DST = 1,
    LLADDR = 2,
}

#[derive(Clone, Debug)]
pub(crate) enum NeighAttr {
    Dst(Ipv4Addr),
    Lladdr([u8; 6]),
}

impl NeighAttr {
    pub(crate) fn class(&self) -> NeighAttrClass {
        match self {
            Self::Dst(_) => NeighAttrClass::DST,
            Self::Lladdr(_) => NeighAttrClass::LLADDR,
        }
    }
}

impl Attribute for NeighAttr {
    fn type_(&self) -> u16 {
        self.class() as u16
    }

    fn payload_as_bytes(&self) -> &[u8] {
        match self {
            Self::Dst(address) => address.as_octets(),
            Self::Lladdr(address) => address,
        }
    }

    fn read_from(
        header: &CAttrHeader,
        reader: &mut dyn MultiRead,
    ) -> Result<ContinueAttrRead<Self>> {
        let len = header.payload_len();
        let Ok(class) = NeighAttrClass::try_from(header.type_()) else {
            reader.skip_some(len);
            return Ok(ContinueAttrRead::SkippedUnsupported);
        };
        let attr = match (class, len) {
            (NeighAttrClass::DST, 4) => {
                Self::Dst(Ipv4Addr::from(reader.read_val_opt::<[u8; 4]>()?.unwrap()))
            }
            (NeighAttrClass::LLADDR, 6) => Self::Lladdr(reader.read_val_opt::<[u8; 6]>()?.unwrap()),
            (NeighAttrClass::UNSPEC, _) => {
                reader.skip_some(len);
                return Ok(ContinueAttrRead::SkippedUnsupported);
            }
            _ => {
                reader.skip_some(len);
                return Ok(ContinueAttrRead::SkippedInvalid(errno!(
                    EINVAL,
                    "the neighbor attribute is invalid"
                )));
            }
        };
        Ok(ContinueAttrRead::Parsed(attr))
    }
}
