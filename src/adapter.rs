//! Deteksi adapter jaringan, terutama adapter USB4/Thunderbolt P2P yang dibuat
//! Windows ketika dua PC disambungkan langsung lewat kabel USB-C.

use std::net::{IpAddr, SocketAddr, SocketAddrV4, SocketAddrV6};

use windows_sys::core::GUID;
use windows_sys::Win32::NetworkManagement::IpHelper::{
    ConvertInterfaceGuidToLuid, ConvertInterfaceLuidToIndex,
};
use winreg::{enums::HKEY_LOCAL_MACHINE, RegKey};

#[derive(Clone, Debug, PartialEq)]
pub struct Adapter {
    /// GUID adapter; stabil walau nama tampilannya berubah.
    pub id: String,
    pub name: String,
    pub description: String,
    pub index: u32,
    pub up: bool,
    pub is_cable: bool,
    pub speed_bps: u64,
    pub ips: Vec<IpAddr>,
}

impl Adapter {
    /// Alamat tempat aplikasi mendengarkan. IPv6 hanya link-local, supaya
    /// aplikasi tidak pernah terbuka ke internet.
    pub fn bind_addrs(&self) -> Vec<SocketAddr> {
        self.ips
            .iter()
            .filter_map(|ip| match ip {
                IpAddr::V4(v4) => Some(SocketAddr::V4(SocketAddrV4::new(*v4, 0))),
                IpAddr::V6(v6) if v6.is_unicast_link_local() => {
                    Some(SocketAddr::V6(SocketAddrV6::new(*v6, 0, 0, self.index)))
                }
                _ => None,
            })
            .collect()
    }
}

/// Nama driver bawaan Windows: "USB4(TM) P2P Network Adapter".
/// Driver Intel lama: "Thunderbolt(TM) Networking".
pub fn is_cable_description(description: &str) -> bool {
    let d = description.to_lowercase();
    d.contains("usb4") || d.contains("thunderbolt")
}

pub fn list() -> Vec<Adapter> {
    let Ok(raw) = ipconfig::get_adapters() else {
        return Vec::new();
    };
    let mut out: Vec<Adapter> = raw
        .iter()
        .filter(|a| a.if_type() != ipconfig::IfType::SoftwareLoopback)
        .map(|a| {
            let up = a.oper_status() == ipconfig::OperStatus::IfOperStatusUp;
            Adapter {
                id: a.adapter_name().to_string(),
                name: a.friendly_name().to_string(),
                description: a.description().to_string(),
                index: index_from_guid(a.adapter_name()).unwrap_or_else(|| a.ipv6_if_index()),
                up,
                is_cable: is_cable_description(a.description()),
                speed_bps: if up { a.transmit_link_speed() } else { 0 },
                ips: a.ip_addresses().to_vec(),
            }
        })
        .collect();
    out.sort_by_key(|a| (!a.is_cable, !a.up, a.name.clone()));
    out
}

/// Nomor interface dari GUID adapter. `ipv6_if_index` tidak bisa diandalkan:
/// nilainya 0 kalau IPv6 dimatikan di adapter itu.
fn index_from_guid(name: &str) -> Option<u32> {
    let hex = name.trim_matches(['{', '}']).replace('-', "");
    if hex.len() != 32 {
        return None;
    }
    let guid = GUID::from_u128(u128::from_str_radix(&hex, 16).ok()?);
    // SAFETY: semua pointer menunjuk ke variabel lokal yang hidup selama pemanggilan.
    unsafe {
        let mut luid = std::mem::zeroed();
        let mut index = 0;
        let ok = ConvertInterfaceGuidToLuid(&guid, &mut luid) == 0
            && ConvertInterfaceLuidToIndex(&luid, &mut index) == 0;
        (ok && index != 0).then_some(index)
    }
}

/// Apakah PC ini punya controller USB4 yang dikelola Windows?
pub fn has_usb4_controller() -> bool {
    RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SYSTEM\CurrentControlSet\Services\Usb4HostRouter\Enum")
        .and_then(|k| k.get_value::<u32, _>("Count"))
        .map(|n| n > 0)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_cable_adapters() {
        assert!(is_cable_description("USB4(TM) P2P Network Adapter"));
        assert!(is_cable_description("Thunderbolt(TM) Networking"));
        assert!(!is_cable_description("RZ616 Wi-Fi 6E 160MHz"));
        assert!(!is_cable_description("Realtek PCIe GbE Family Controller"));
    }

    #[test]
    fn index_does_not_depend_on_ipv6() {
        for a in ipconfig::get_adapters().unwrap() {
            if a.if_type() == ipconfig::IfType::SoftwareLoopback {
                continue;
            }
            let index = index_from_guid(a.adapter_name()).unwrap_or_else(|| panic!("{}", a.friendly_name()));
            if a.ipv6_if_index() != 0 {
                assert_eq!(index, a.ipv6_if_index(), "{}", a.friendly_name());
            }
        }
        assert_eq!(index_from_guid("bukan guid"), None);
    }

}
