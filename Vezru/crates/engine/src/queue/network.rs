use super::{QueueError, Result, is_loopback};
use reqwest::{
    Client, Url,
    dns::{Addrs, Name, Resolve, Resolving},
    redirect::Policy,
};
use std::{
    error::Error,
    net::{IpAddr, Ipv4Addr},
    sync::Arc,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Network {
    #[default]
    Local,
    Public,
    Fixture,
}

impl Network {
    pub(super) fn client(self) -> Result<Client> {
        let builder = crate::client_builder().redirect(Policy::none());
        let builder = match self {
            Self::Local => builder,
            Self::Fixture => builder.no_proxy(),
            Self::Public => builder.no_proxy().dns_resolver(Arc::new(PublicResolver)),
        };
        builder
            .build()
            .map_err(super::DownloadError::from)
            .map_err(Into::into)
    }

    pub(super) fn validate(self, url: &Url) -> Result<()> {
        let allowed = match self {
            Self::Local => true,
            Self::Fixture => is_loopback(url),
            Self::Public => match url.host() {
                Some(url::Host::Domain(host)) => {
                    let host = host.trim_end_matches('.');
                    host.contains('.') && !host.ends_with(".localhost")
                }
                Some(url::Host::Ipv4(ip)) => public(IpAddr::V4(ip)),
                Some(url::Host::Ipv6(ip)) => public(IpAddr::V6(ip)),
                None => false,
            },
        };
        if allowed {
            Ok(())
        } else {
            Err(QueueError::NetworkPolicy)
        }
    }

    pub(super) fn encode(self) -> &'static str {
        match self {
            Self::Local => "",
            Self::Public => "public",
            Self::Fixture => "fixture",
        }
    }

    pub(super) fn decode(value: &str) -> Result<Self> {
        match value {
            "" => Ok(Self::Local),
            "public" => Ok(Self::Public),
            "fixture" => Ok(Self::Fixture),
            _ => Err(QueueError::Record),
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("the host did not resolve exclusively to public addresses")]
struct BlockedAddress;

pub(super) fn blocked_dns(error: &reqwest::Error) -> bool {
    let mut source = error.source();
    while let Some(error) = source {
        if error.is::<BlockedAddress>() {
            return true;
        }
        source = error.source();
    }
    false
}

struct PublicResolver;

impl Resolve for PublicResolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let addresses = tokio::net::lookup_host((name.as_str(), 0))
                .await?
                .collect::<Vec<_>>();
            if addresses.is_empty() || addresses.iter().any(|address| !public(address.ip())) {
                return Err(Box::new(BlockedAddress) as Box<dyn Error + Send + Sync>);
            }
            Ok(Box::new(addresses.into_iter()) as Addrs)
        })
    }
}

pub(super) fn public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(ip) => public_v4(ip),
        IpAddr::V6(ip) => {
            if let Some(v4) = ip.to_ipv4_mapped() {
                return public_v4(v4);
            }
            let [a, b, ..] = ip.segments();
            (a & 0xe000) == 0x2000
                && !matches!(a, 0x2002 | 0x3fff)
                && !(a == 0x2001 && (b < 0x200 || b == 0x0db8))
        }
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !matches!(
        (a, b, c),
        (0 | 10 | 127 | 224..=255, _, _)
            | (100, 64..=127, _)
            | (169, 254, _)
            | (172, 16..=31, _)
            | (192, 0, 0 | 2)
            | (192, 88, 99)
            | (192, 168, _)
            | (198, 18 | 19, _)
            | (198, 51, 100)
            | (203, 0, 113)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_and_fixture_inputs_are_distinct() {
        for address in [
            "127.0.0.1",
            "10.0.0.8",
            "169.254.169.254",
            "100.64.1.1",
            "[::1]",
            "[::ffff:127.0.0.1]",
            "[fc00::1]",
        ] {
            let url = Url::parse(&format!("http://{address}/fixture")).unwrap();
            assert!(Network::Public.validate(&url).is_err(), "{address}");
        }
        assert!(
            Network::Public
                .validate(&Url::parse("https://example.com/file").unwrap())
                .is_ok()
        );
        assert!(
            Network::Fixture
                .validate(&Url::parse("http://127.0.0.1/file").unwrap())
                .is_ok()
        );
        assert!(
            Network::Fixture
                .validate(&Url::parse("https://example.com/file").unwrap())
                .is_err()
        );
    }
}
