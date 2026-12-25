//! Adapter jaringan, terutama yang muncul ketika dua PC disambungkan langsung
//! lewat kabel: USB4/Thunderbolt, atau Steam Deck dalam mode gadget.

use std::net::{IpAddr, SocketAddr, SocketAddrV4, SocketAddrV6};

pub use crate::os::{has_usb4_controller, list_adapters as list};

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

/// Nama driver di Windows: "USB4(TM) P2P Network Adapter", "Thunderbolt(TM)
/// Networking" (Intel lama), dan "UsbNcm Host Device" (Steam Deck mode gadget).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn is_cable_description(description: &str) -> bool {
    let d = description.to_lowercase();
    d.contains("usb4") || d.contains("thunderbolt") || d.contains("usbncm")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_cable_adapters() {
        assert!(is_cable_description("USB4(TM) P2P Network Adapter"));
        assert!(is_cable_description("Thunderbolt(TM) Networking"));
        assert!(is_cable_description("UsbNcm Host Device"));
        assert!(!is_cable_description("RZ616 Wi-Fi 6E 160MHz"));
        assert!(!is_cable_description("Realtek PCIe GbE Family Controller"));
    }
}
