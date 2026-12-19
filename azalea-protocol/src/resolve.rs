//! Resolve a Minecraft server address into an IP address and port.

use std::{
    cmp::Reverse,
    net::{IpAddr, SocketAddr},
    sync::LazyLock,
};

pub use hickory_resolver::net::NetError as ResolveError;
use hickory_resolver::{
    Resolver, TokioResolver,
    config::{GOOGLE, ResolverConfig},
    net::runtime::TokioRuntimeProvider,
    proto::rr::{Name, RData, rdata::SRV},
};
use tracing::warn;

use crate::address::{DEFAULT_PORT, ServerAddr};

#[doc(hidden)]
#[deprecated(note = "Renamed to ResolveError")]
pub type ResolverError = ResolveError;

static RESOLVER: LazyLock<TokioResolver> = LazyLock::new(|| {
    Resolver::builder_tokio()
        .unwrap_or_else(|_| {
            warn!("System DNS resolver unavailable; falling back to Google DNS.");

            Resolver::builder_with_config(
                ResolverConfig::udp_and_tcp(&GOOGLE),
                TokioRuntimeProvider::new(),
            )
        })
        .build()
        // network-safe: local resolver setup, no server input
        .unwrap()
});

/// Resolve a Minecraft server address into an IP address and port.
///
/// If it's already an IP address, it's returned as-is.
pub async fn resolve_address(mut address: &ServerAddr) -> Result<SocketAddr, ResolveError> {
    let redirect = resolve_srv_redirect(address).await;
    if let Ok(redirect_target) = &redirect {
        address = redirect_target;
    }

    resolve_ip_without_redirects(address).await
}

async fn resolve_ip_without_redirects(address: &ServerAddr) -> Result<SocketAddr, ResolveError> {
    if let Ok(ip) = address.host.parse::<IpAddr>() {
        // no need to do a lookup
        return Ok(SocketAddr::new(ip, address.port));
    }

    let name = Name::from_ascii(&address.host)?;
    let lookup_ip = RESOLVER.lookup_ip(name).await?;

    let ip = lookup_ip
        .iter()
        .next()
        .ok_or(ResolveError::from("No A/AAAA record found"))?;

    Ok(SocketAddr::new(ip, address.port))
}

async fn resolve_srv_redirect(address: &ServerAddr) -> Result<ServerAddr, ResolveError> {
    if address.port != DEFAULT_PORT {
        return Err(ResolveError::from("Port must be 25565 to do a SRV lookup"));
    }
    if address.host.parse::<IpAddr>().is_ok() {
        // an IP address has no SRV records, and `_minecraft._tcp.<ip>` isn't
        // a name worth sending to a DNS server
        return Err(ResolveError::from("IP addresses have no SRV records"));
    }

    let query = format!("_minecraft._tcp.{}", address.host);
    let res = RESOLVER.srv_lookup(query).await?;

    let srv = preferred_srv(
        res.answers()
            .iter()
            .filter_map(|record| match &record.data {
                RData::SRV(srv) => Some(srv),
                _ => None,
            }),
    )
    .ok_or(ResolveError::from("No SRV record found"))?;

    Ok(ServerAddr {
        host: srv.target.to_ascii(),
        port: srv.port,
    })
}

/// The SRV record to connect to: the lowest priority, and among those the
/// highest weight (RFC 2782 has clients try lower priorities first and
/// prefer higher weights). The order the DNS server happened to answer in
/// isn't one.
fn preferred_srv<'a>(records: impl Iterator<Item = &'a SRV>) -> Option<&'a SRV> {
    records.min_by_key(|srv| (srv.priority, Reverse(srv.weight)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn srv(priority: u16, weight: u16, target: &str) -> SRV {
        SRV::new(priority, weight, 25565, Name::from_ascii(target).unwrap())
    }

    #[test]
    fn srv_records_are_picked_by_priority_then_weight() {
        let records = [
            srv(20, 100, "backup.example.com."),
            srv(10, 5, "light.example.com."),
            srv(10, 50, "heavy.example.com."),
            srv(30, 0, "last.example.com."),
        ];
        let picked = preferred_srv(records.iter()).unwrap();
        assert_eq!(picked.target.to_ascii(), "heavy.example.com.");

        let picked = preferred_srv(records.iter().rev()).unwrap();
        assert_eq!(picked.target.to_ascii(), "heavy.example.com.");

        assert!(preferred_srv(std::iter::empty()).is_none());
    }

    /// No DNS query is made for an IP address (IPv4 or IPv6): the SRV step
    /// stops before it reaches the resolver.
    #[tokio::test]
    async fn ip_addresses_skip_the_srv_lookup() {
        for host in ["127.0.0.1", "::1", "2001:db8::1"] {
            let address = ServerAddr {
                host: host.to_owned(),
                port: DEFAULT_PORT,
            };
            let error = resolve_srv_redirect(&address).await.unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("IP addresses have no SRV records"),
                "{error}"
            );
            let resolved = resolve_address(&address).await.unwrap();
            assert_eq!(resolved, SocketAddr::new(host.parse().unwrap(), 25565));
        }

        let bracketed = ServerAddr::try_from("[::1]:25570").unwrap();
        assert_eq!(
            resolve_address(&bracketed).await.unwrap(),
            "[::1]:25570".parse().unwrap()
        );
    }
}
