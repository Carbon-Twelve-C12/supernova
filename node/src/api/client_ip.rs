//! Which address a request is counted against.
//!
//! Rate limits and lockouts are per client address. Behind a reverse proxy every connection
//! comes from the proxy, so the real address is taken from `X-Real-IP`, but only when the
//! connection comes from a proxy we trust: anyone else could write what they like there.

use actix_web::{http::header::HeaderMap, web};
use std::net::IpAddr;

/// Reverse proxies whose `X-Real-IP` header is believed, besides loopback.
#[derive(Debug, Clone, Default)]
pub struct TrustedProxies(Vec<(IpAddr, u8)>);

impl TrustedProxies {
    /// Parse `api.trusted_proxies`: addresses (`172.18.0.1`) or ranges (`172.18.0.0/16`).
    pub fn parse(entries: &[String]) -> Result<Self, String> {
        entries
            .iter()
            .map(|entry| {
                let invalid = || format!("invalid address or range '{entry}'");
                let (addr, len) = match entry.split_once('/') {
                    Some((addr, len)) => {
                        (addr, Some(len.trim().parse::<u8>().map_err(|_| invalid())?))
                    }
                    None => (entry.as_str(), None),
                };
                let addr: IpAddr = addr.trim().parse().map_err(|_| invalid())?;
                let max = if addr.is_ipv4() { 32 } else { 128 };
                let len = len.unwrap_or(max);
                if len > max {
                    return Err(invalid());
                }
                // Clients are compared in this form, see `client_ip`.
                let canonical = addr.to_canonical();
                let len = if canonical.is_ipv4() && addr.is_ipv6() {
                    len.saturating_sub(96)
                } else {
                    len
                };
                // A range covering every address would let any client choose its own.
                if len == 0 {
                    return Err(invalid());
                }
                Ok((canonical, len))
            })
            .collect::<Result<_, _>>()
            .map(Self)
    }

    fn contains(&self, ip: IpAddr) -> bool {
        self.0.iter().any(|(net, len)| match (net, ip) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                (u32::from(*net) ^ u32::from(ip)).leading_zeros() >= u32::from(*len)
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                (u128::from(*net) ^ u128::from(ip)).leading_zeros() >= u32::from(*len)
            }
            _ => false,
        })
    }
}

/// The address to count a client under: IPv6 users get a whole /64 network and could take a
/// new address for every request, so only the network part counts.
fn limiter_address(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(v6) => IpAddr::V6((u128::from(v6) >> 64 << 64).into()),
        v4 => v4,
    }
}

/// The client's address (IPv6: its /64 network), or `None` when the connection has none.
pub(crate) fn client_ip(
    peer: Option<IpAddr>,
    headers: &HeaderMap,
    trusted: Option<&web::Data<TrustedProxies>>,
) -> Option<IpAddr> {
    let peer = peer?.to_canonical();
    if peer.is_loopback() || trusted.is_some_and(|t| t.contains(peer)) {
        let real_ip = headers
            .get("x-real-ip")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<IpAddr>().ok());
        if let Some(ip) = real_ip {
            return Some(limiter_address(ip));
        }
    }
    Some(limiter_address(peer))
}

#[cfg(test)]
mod tests {
    use super::*;
    use actix_web::test::TestRequest;

    #[test]
    fn real_ip_header_is_believed_only_from_trusted_proxies() {
        let trusted = TrustedProxies::parse(&["172.18.0.0/16".into(), "fd00::1".into()]).unwrap();
        let trusted = web::Data::new(trusted);
        let seen = |peer: &str| {
            let req = TestRequest::default()
                .insert_header(("x-real-ip", "203.0.113.9"))
                .to_http_request();
            client_ip(Some(peer.parse().unwrap()), req.headers(), Some(&trusted))
                .unwrap()
                .to_string()
        };
        for proxy in [
            "127.0.0.1",
            "::1",
            "172.18.0.1",
            "::ffff:172.18.4.4",
            "fd00::1",
        ] {
            assert_eq!(seen(proxy), "203.0.113.9", "{proxy}");
        }
        for stranger in ["172.19.0.1", "8.8.8.8", "::1:0"] {
            assert_ne!(seen(stranger), "203.0.113.9");
        }
        for bad in [
            "0.0.0.0/0",
            "10.0.0.0/33",
            "proxy",
            "10.0.0.0/x",
            "::ffff:0.0.0.0/96",
        ] {
            assert!(TrustedProxies::parse(&[bad.into()]).is_err(), "{bad}");
        }
        for (entry, inside, outside) in [
            ("::ffff:172.18.0.1", "172.18.0.1", "172.18.0.2"),
            ("::ffff:172.18.0.0/112", "172.18.4.4", "172.19.0.1"),
            (" 172.18.0.0 / 16 ", "172.18.4.4", "172.19.0.1"),
        ] {
            let proxies = TrustedProxies::parse(&[entry.into()]).unwrap();
            assert!(proxies.contains(inside.parse().unwrap()), "{entry}");
            assert!(!proxies.contains(outside.parse().unwrap()), "{entry}");
        }
    }

    /// One IPv6 user must not get a fresh limit with every address of their network.
    #[test]
    fn addresses_of_one_ipv6_network_share_a_limit() {
        let seen = |peer: &str| {
            let req = TestRequest::default().to_http_request();
            client_ip(Some(peer.parse().unwrap()), req.headers(), None).unwrap()
        };
        assert_eq!(seen("2001:db8:1:2::1"), seen("2001:db8:1:2:ffff::9"));
        assert_ne!(seen("2001:db8:1:2::1"), seen("2001:db8:1:3::1"));
        assert_ne!(seen("::ffff:203.0.113.1"), seen("::ffff:203.0.113.2"));
    }
}
