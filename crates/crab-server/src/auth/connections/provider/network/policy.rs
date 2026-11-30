use super::*;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

#[derive(Clone, Copy)]
pub(super) enum Policy {
    Platform {
        allow_http: bool,
    },
    Tenant {
        tenant: Uuid,
        loopback_development: bool,
    },
}

fn loopback_url(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain("localhost")) => true,
        _ => false,
    }
}

impl Policy {
    pub(super) fn connection_test(owner: Owner, public_url: &Url) -> Result<Self, AuthError> {
        match owner {
            Owner::Platform => Ok(Self::Platform {
                allow_http: public_url.scheme() == "http",
            }),
            Owner::Tenant { tenant } if !tenant.is_nil() => Ok(Self::Tenant {
                tenant,
                loopback_development: public_url.scheme() == "http" && loopback_url(public_url),
            }),
            _ => Err(AuthError::Invalid),
        }
    }

    pub(super) fn allow_http(self) -> bool {
        match self {
            Self::Platform { allow_http } => allow_http,
            Self::Tenant {
                loopback_development,
                ..
            } => loopback_development,
        }
    }

    pub(super) fn validate_addresses(
        self,
        url: &Url,
        addresses: &[SocketAddr],
    ) -> Result<(), AuthError> {
        let allowed = match self {
            // Platform registrations retain installation-trusted private HTTPS.
            Self::Platform { .. } => {
                url.scheme() != "http" || addresses.iter().all(|a| a.ip().is_loopback())
            }
            Self::Tenant {
                loopback_development,
                ..
            } => {
                let local = loopback_development
                    && loopback_url(url)
                    && addresses.iter().all(|a| a.ip().is_loopback());
                local || (url.scheme() == "https" && addresses.iter().all(|a| public_ip(a.ip())))
            }
        };
        if allowed {
            Ok(())
        } else {
            Err(AuthError::Invalid)
        }
    }
}

// Tenant endpoints use ordinary public unicast. Special-purpose and transition
// ranges are refused conservatively, including IPv4-mapped/NAT64 IPv6 forms.
fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => public_v4(ip),
        IpAddr::V6(ip) => public_v6(ip),
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(a == 0
        || ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || a >= 224
        || (a == 100 && b & 0xc0 == 0x40)
        || (a == 192 && b == 0 && (c == 0 || c == 2))
        || (a == 192 && b == 88 && c == 99)
        || (a == 198 && b & 0xfe == 18)
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113))
}

fn public_v6(ip: Ipv6Addr) -> bool {
    let segments = ip.segments();
    // 2000::/3 is the allocated global-unicast range; the exclusions below
    // cover its special protocol, transition and documentation allocations.
    segments[0] & 0xe000 == 0x2000
        && !(segments[0] == 0x2001 && (segments[1] < 0x200 || segments[1] == 0xdb8))
        && segments[0] != 0x2002
        && !(segments[0] == 0x3fff && segments[1] & 0xf000 == 0)
}
