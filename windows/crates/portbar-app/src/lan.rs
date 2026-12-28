//! Read local interface addresses; never open or expose additional network ports.
use std::net::Ipv4Addr;
use windows::Win32::{
    Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR},
    NetworkManagement::IpHelper::{GetIpAddrTable, MIB_IPADDRTABLE},
};
pub fn local_ipv4() -> Vec<Ipv4Addr> {
    unsafe {
        let mut len = 0;
        if GetIpAddrTable(None, &mut len, false) != ERROR_INSUFFICIENT_BUFFER.0
            || len == 0
            || len > 1024 * 1024
        {
            return vec![];
        }
        let mut buf = vec![0u32; (len as usize).div_ceil(4)];
        let ptr = buf.as_mut_ptr().cast::<MIB_IPADDRTABLE>();
        if GetIpAddrTable(Some(ptr), &mut len, false) != NO_ERROR.0 {
            return vec![];
        }
        let count = (*ptr).dwNumEntries as usize;
        let start = std::ptr::addr_of!((*ptr).table)
            .cast::<windows::Win32::NetworkManagement::IpHelper::MIB_IPADDRROW_XP>();
        if count > 1024
            || 4 + count
                * std::mem::size_of::<windows::Win32::NetworkManagement::IpHelper::MIB_IPADDRROW_XP>(
                )
                > len as usize
        {
            return vec![];
        }
        let mut addresses = std::slice::from_raw_parts(start, count)
            .iter()
            .map(|r| Ipv4Addr::from(r.dwAddr.to_ne_bytes()))
            .filter(|ip| {
                !ip.is_loopback()
                    && !ip.is_unspecified()
                    && !ip.is_link_local()
                    && !ip.is_multicast()
                    && !ip.is_broadcast()
            })
            .collect::<Vec<_>>();
        addresses.sort_by_key(|ip| (!ip.is_private(), ip.octets()));
        addresses.dedup();
        addresses
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn address_list_does_not_include_loopback() {
        assert!(local_ipv4()
            .iter()
            .all(|a| !a.is_loopback() && !a.is_unspecified()));
    }
    #[test]
    fn qr_encodes_lan_url_locally() {
        let code = qrcode::QrCode::new(b"http://192.168.1.6:3000").unwrap();
        assert!(code.width() >= 21);
        assert_eq!(code[(0, 0)], qrcode::Color::Dark);
    }
}
