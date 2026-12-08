//! Network addresses in the shape the `address` npm package produced:
//! first non-loopback IPv4 / IPv6, and the adapter MAC.

use windows::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GET_ADAPTERS_ADDRESSES_FLAGS, GAA_FLAG_SKIP_ANYCAST,
    GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR, SOCKADDR_IN, SOCKADDR_IN6};

/// Read the four bytes of an IN_ADDR without depending on its union layout.
fn bytemuck_like(v: &windows::Win32::Networking::WinSock::IN_ADDR) -> [u8; 4] {
    unsafe { std::slice::from_raw_parts(v as *const _ as *const u8, 4) }
        .try_into()
        .unwrap()
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Addresses {
    pub ip: Option<String>,
    pub ipv6: Option<String>,
    pub mac: Option<String>,
}

/// Walk the adapter list once; the first physical, up adapter supplies the
/// values (`address` skipped loopback and picked the first usable interface).
pub fn addresses() -> Addresses {
    unsafe {
        let flags: GET_ADAPTERS_ADDRESSES_FLAGS = GET_ADAPTERS_ADDRESSES_FLAGS(
            GAA_FLAG_SKIP_ANYCAST.0 | GAA_FLAG_SKIP_MULTICAST.0,
        );
        let mut len = 16 * 1024u32;
        let mut buf = vec![0u8; len as usize];
        let mut rc = GetAdaptersAddresses(
            AF_UNSPEC.0 as u32,
            flags,
            None,
            Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
            &mut len,
        );
        if rc == 122 {
            // ERROR_INSUFFICIENT_BUFFER: resize and retry.
            buf = vec![0u8; len as usize];
            rc = GetAdaptersAddresses(
                AF_UNSPEC.0 as u32,
                flags,
                None,
                Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
                &mut len,
            );
        }
        if rc != 0 {
            return Addresses::default();
        }

        let mut out = Addresses::default();
        let mut current = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
        while !current.is_null() {
            let adapter = unsafe { &*current };
            if adapter.OperStatus == IfOperStatusUp
                && adapter.IfType != 24
            {
                if out.mac.is_none() && adapter.PhysicalAddressLength > 0 {
                    let mac: Vec<String> = adapter
                        .PhysicalAddress
                        .iter()
                        .take(adapter.PhysicalAddressLength as usize)
                        .map(|b| format!("{b:02X}"))
                        .collect();
                    if !mac.is_empty() {
                        out.mac = Some(mac.join(":"));
                    }
                }
                let mut unicast = adapter.FirstUnicastAddress;
                while !unicast.is_null() {
                    let ua = unsafe { &*unicast };
                    let sa = ua.Address.lpSockaddr;
                    let family = unsafe { (*sa).sa_family };
                    if family == AF_INET && out.ip.is_none() {
                        let v = unsafe { (*(sa as *const SOCKADDR_IN)).sin_addr };
                        // The crate exposes the network-order bytes directly.
                        let b: [u8; 4] = bytemuck_like(&v);
                        out.ip = Some(format!("{}.{}.{}.{}", b[0], b[1], b[2], b[3]));
                    } else if family == AF_INET6 && out.ipv6.is_none() {
                        let b = unsafe {
                            (*(sa as *const SOCKADDR_IN6)).sin6_addr.u.Byte
                        };
                        let segs: Vec<String> = (0..8)
                            .map(|i| {
                                format!("{:x}", u16::from_be_bytes([b[i * 2], b[i * 2 + 1]]))
                            })
                            .collect();
                        out.ipv6 = Some(segs.join(":"));
                    }
                    unicast = ua.Next;
                }
            }
            current = adapter.Next;
        }
        out
    }
}
