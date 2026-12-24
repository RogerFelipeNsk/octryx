//! Faixas de destino sempre proibidas, mesmo com o domínio liberado.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

pub(crate) fn is_forbidden(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => forbidden_v4(v4),
        IpAddr::V6(v6) => forbidden_v6(v6),
    }
}

fn forbidden_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    a == 0                                   // 0.0.0.0/8 (inclui não especificado)
        || a == 10                           // privado
        || (a == 100 && (64..=127).contains(&b)) // CGNAT 100.64/10
        || a == 127                          // loopback
        || (a == 169 && b == 254)            // link-local (inclui metadados de nuvem)
        || (a == 172 && (16..=31).contains(&b))
        || (a == 192 && b == 0 && (c == 0 || c == 2)) // 192.0.0/24 e documentação
        || (a == 192 && b == 88 && c == 99)  // 6to4 relay (legado)
        || (a == 192 && b == 168)
        || (a == 198 && (b == 18 || b == 19)) // benchmark
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
        || a >= 224 // multicast, reservado e broadcast
}

fn forbidden_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    // IPv4 embutido ou compatível, sempre recusado: ::/96, ::ffff:0:0/96.
    if s[..5] == [0, 0, 0, 0, 0] && (s[5] == 0 || s[5] == 0xffff) {
        return true;
    }
    s[0] == 0x0064 && s[1] == 0xff9b                   // NAT64 (64:ff9b::/32 cobre /96 e /48 locais)
        || s[0] == 0x2002                              // 6to4
        || s[0] == 0x2001 && (s[1] == 0 || s[1] == 0x0db8) // Teredo e documentação
        || s[0] == 0x0100 && s[1] == 0 && s[2] == 0 && s[3] == 0 // descarte 100::/64
        || s[0] & 0xff00 == 0xff00                     // multicast
        || s[0] & 0xfe00 == 0xfc00                     // ULA
        || s[0] & 0xffc0 == 0xfe80                     // link-local
        || s[0] & 0xffc0 == 0xfec0                     // site-local (legado)
        || ip.is_unspecified()
        || ip.is_loopback()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn faixas_proibidas() {
        for s in [
            "0.0.0.0",
            "0.1.2.3",
            "10.0.0.1",
            "100.64.0.1",
            "100.127.255.255",
            "127.0.0.1",
            "127.9.9.9",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.0.0.1",
            "192.0.2.1",
            "192.168.1.1",
            "198.18.0.1",
            "198.19.255.255",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "239.1.1.1",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "ff02::1",
            "fc00::1",
            "fd12::1",
            "fe80::1",
            "febf::1",
            "::ffff:8.8.8.8",
            "::ffff:127.0.0.1",
            "::8.8.8.8",
            "2002:0808:0808::1",
            "2002:7f00:1::1",
            "64:ff9b::808:808",
            "64:ff9b::7f00:1",
            "64:ff9b:1::1",
            "2001::1",
            "2001:db8::1",
        ] {
            assert!(is_forbidden(s.parse().unwrap()), "{s}");
        }
    }

    #[test]
    fn publicos_passam() {
        for s in [
            "8.8.8.8",
            "93.184.216.34",
            "100.63.255.255",
            "100.128.0.1",
            "172.15.0.1",
            "172.32.0.1",
            "198.17.0.1",
            "198.20.0.1",
            "223.255.255.255",
            "2606:4700::1111",
            "2a00:1450::1",
        ] {
            assert!(!is_forbidden(s.parse().unwrap()), "{s}");
        }
    }
}
