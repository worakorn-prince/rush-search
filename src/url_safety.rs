//! SSRF (Server-Side Request Forgery) guard.
//!
//! Validates URLs before fetching to prevent access to internal/private IP addresses,
//! loopback, link-local, metadata endpoints, and other unsafe destinations.
//! Configuration-controlled via `AppConfig::safety.allow_private_hosts`.

use crate::config::AppConfig;
use crate::error::AppError;
use std::net::{IpAddr, Ipv4Addr};
use url::Url;

/// Check if an IP address is a loopback address (127.0.0.0/8, ::1).
fn is_loopback(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => v6.is_loopback(),
    }
}

/// Check if an IP address is a link-local address (169.254.0.0/16, fe80::/10).
fn is_link_local(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_link_local(),
        IpAddr::V6(v6) => v6.is_unicast_link_local(),
    }
}

/// Check if an IP address is a private address (RFC 1918).
fn is_private(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            // 10.0.0.0/8
            if v4.octets()[0] == 10 {
                return true;
            }
            // 172.16.0.0/12
            if v4.octets()[0] == 172 && (16..=31).contains(&v4.octets()[1]) {
                return true;
            }
            // 192.168.0.0/16
            if v4.octets()[0] == 192 && v4.octets()[1] == 168 {
                return true;
            }
            false
        }
        IpAddr::V6(v6) => {
            // Unique Local Addresses (fc00::/7) - RFC 4193
            let first = v6.segments()[0];
            (first & 0xfe00) == 0xfc00
        }
    }
}

/// Check if an IP address is reserved/multicast/unspecified.
fn is_reserved_or_multicast(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_multicast()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_unspecified()
                || v4.octets()[0] == 0 // "this network"
                || v4.octets()[0] >= 240 // Class E / reserved
        }
        IpAddr::V6(v6) => {
            v6.is_multicast()
                || v6.is_unspecified()
                || v6.segments()[0] == 0x2001 && v6.segments()[1] == 0xdb8 // documentation
        }
    }
}

/// Check if an IP address is a known cloud metadata endpoint.
fn is_metadata_endpoint(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            // 169.254.169.254 - AWS, GCP, Azure IMDS
            // 169.254.169.250 - GCP metadata
            // 169.254.169.253 - Azure IMDS (additional)
            octets[0] == 169
                && octets[1] == 254
                && octets[2] == 169
                && matches!(octets[3], 250 | 253 | 254)
        }
        IpAddr::V6(_) => false, // No known IPv6 metadata endpoints in this range
    }
}

/// Fold IPv6 addresses that embed an IPv4 address into that IPv4 address.
///
/// Two encodings are handled:
/// - IPv4-mapped IPv6 (`::ffff:a.b.c.d`) via `Ipv6Addr::to_ipv4_mapped`.
/// - NAT64 well-known prefix `64:ff9b::/96` (RFC 6052): the last 32 bits are
///   the embedded IPv4 address.
///
/// Normalizing first means loopback/link-local/private/metadata checks run
/// against the address that will actually be reached, closing the
/// `::ffff:127.0.0.1` style bypass.
fn normalize_ip(ip: IpAddr) -> IpAddr {
    let IpAddr::V6(v6) = ip else {
        return ip;
    };
    if let Some(v4) = v6.to_ipv4_mapped() {
        return IpAddr::V4(v4);
    }
    let segments = v6.segments();
    let is_nat64 = segments[0] == 0x0064
        && segments[1] == 0xff9b
        && segments[2] == 0
        && segments[3] == 0
        && segments[4] == 0
        && segments[5] == 0;
    if is_nat64 {
        let octets = [
            (segments[6] >> 8) as u8,
            (segments[6] & 0x00ff) as u8,
            (segments[7] >> 8) as u8,
            (segments[7] & 0x00ff) as u8,
        ];
        return IpAddr::V4(Ipv4Addr::from(octets));
    }
    IpAddr::V6(v6)
}

/// Validate that a URL is safe to fetch.
///
/// Checks performed:
/// - URL must parse successfully and have an http/https scheme.
/// - Host must resolve to an IP address (DNS resolution is NOT performed here;
///   this checks only if the host is already an IP literal).
/// - If host is an IP literal, it must not be loopback, link-local, private,
///   reserved, multicast, or a cloud metadata endpoint.
/// - If `allow_private_hosts` is true, private/link-local/loopback checks are skipped.
///
/// Returns `Ok(())` if the URL passes all checks, `Err(AppError::UnsafeURLError)` otherwise.
pub fn is_safe_url(url: &str, config: &AppConfig) -> Result<(), AppError> {
    let parsed =
        Url::parse(url).map_err(|e| AppError::UnsafeURLError(format!("invalid URL: {e}")))?;

    // Only allow http/https schemes
    match parsed.scheme() {
        "http" | "https" => {}
        scheme => {
            return Err(AppError::UnsafeURLError(format!(
                "scheme '{}' not allowed (only http/https)",
                scheme
            )));
        }
    }

    // If host is an IP literal, validate it directly
    if let Some(host) = parsed.host() {
        match host {
            url::Host::Ipv4(ip) => {
                let ip_addr = IpAddr::V4(ip);
                check_ip_safety(&ip_addr, config, url)?;
            }
            url::Host::Ipv6(ip) => {
                let ip_addr = IpAddr::V6(ip);
                check_ip_safety(&ip_addr, config, url)?;
            }
            url::Host::Domain(domain) => {
                // Domain names are allowed; DNS resolution happens at fetch time.
                // We could add a deny-list for known metadata domains here if needed.
                // For now, only IP literals are checked.
                // Optional: block obvious metadata domains
                if is_metadata_domain(domain) && !config.safety.allow_private_hosts {
                    return Err(AppError::UnsafeURLError(format!(
                        "metadata domain '{}' not allowed",
                        domain
                    )));
                }
            }
        }
    }

    Ok(())
}

/// Validate a single resolved IP address against safety rules.
///
/// Normalizes IPv4-mapped IPv6 / NAT64 addresses before checking so wrapped
/// loopback/link-local/private/metadata addresses cannot slip through.
pub fn is_safe_ip(ip: &IpAddr, config: &AppConfig, context: &str) -> Result<(), AppError> {
    check_ip_safety(ip, config, context)
}

/// Validate that every resolved IP for `host` is safe (fail closed).
///
/// Returns an error when `ips` is empty or when any IP is unsafe. All IPs must
/// pass for this to return `Ok`.
pub fn validate_resolved_ips(
    host: &str,
    ips: &[IpAddr],
    config: &AppConfig,
) -> Result<(), AppError> {
    if ips.is_empty() {
        return Err(AppError::UnsafeURLError(format!(
            "no IP addresses resolved for host '{host}'"
        )));
    }
    for ip in ips {
        check_ip_safety(ip, config, host)?;
    }
    Ok(())
}

/// Validate an IP address against safety rules.
fn check_ip_safety(ip: &IpAddr, config: &AppConfig, original_url: &str) -> Result<(), AppError> {
    // Normalize IPv4-mapped IPv6 and NAT64 addresses to plain IPv4 first so a
    // wrapped loopback/link-local/private/metadata address cannot slip through.
    let normalized = normalize_ip(*ip);
    let ip = &normalized;

    // Always block metadata endpoints regardless of allow_private_hosts
    if is_metadata_endpoint(ip) {
        return Err(AppError::UnsafeURLError(format!(
            "metadata endpoint IP '{}' not allowed for {}",
            ip, original_url
        )));
    }

    // If allow_private_hosts is true, skip private/link-local/loopback checks
    if config.safety.allow_private_hosts {
        // Still block reserved/multicast
        if is_reserved_or_multicast(ip) {
            return Err(AppError::UnsafeURLError(format!(
                "reserved/multicast IP '{}' not allowed for {}",
                ip, original_url
            )));
        }
        return Ok(());
    }

    // Default: block loopback, link-local, private, reserved, multicast
    if is_loopback(ip) {
        return Err(AppError::UnsafeURLError(format!(
            "loopback IP '{}' not allowed for {}",
            ip, original_url
        )));
    }
    if is_link_local(ip) {
        return Err(AppError::UnsafeURLError(format!(
            "link-local IP '{}' not allowed for {}",
            ip, original_url
        )));
    }
    if is_private(ip) {
        return Err(AppError::UnsafeURLError(format!(
            "private IP '{}' not allowed for {}",
            ip, original_url
        )));
    }
    if is_reserved_or_multicast(ip) {
        return Err(AppError::UnsafeURLError(format!(
            "reserved/multicast IP '{}' not allowed for {}",
            ip, original_url
        )));
    }

    Ok(())
}

/// Check if a domain name is a known metadata endpoint domain.
fn is_metadata_domain(domain: &str) -> bool {
    let domain = domain.to_ascii_lowercase();
    // Common metadata service domains
    matches!(
        domain.as_str(),
        "metadata.google.internal"
            | "metadata"
            | "169.254.169.254"
            | "metadata.azure.com"
            | "metadata.packet.net"
            | "metadata.scaleway.com"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;

    fn test_config(allow_private: bool) -> AppConfig {
        let mut config = AppConfig::default();
        config.safety.allow_private_hosts = allow_private;
        config
    }

    #[test]
    fn test_safe_public_urls() {
        let config = test_config(false);
        assert!(is_safe_url("https://example.com", &config).is_ok());
        assert!(is_safe_url("http://example.com/path?query=1", &config).is_ok());
        assert!(is_safe_url("https://www.google.com", &config).is_ok());
        assert!(is_safe_url("https://github.com/rust-lang/rust", &config).is_ok());
    }

    #[test]
    fn test_unsafe_loopback_ipv4() {
        let config = test_config(false);
        assert!(is_safe_url("http://127.0.0.1", &config).is_err());
        assert!(is_safe_url("http://127.0.0.1:8080", &config).is_err());
        assert!(is_safe_url("https://127.1.2.3", &config).is_err());
    }

    #[test]
    fn test_unsafe_loopback_ipv6() {
        let config = test_config(false);
        assert!(is_safe_url("http://[::1]", &config).is_err());
        assert!(is_safe_url("https://[::1]:8080", &config).is_err());
    }

    #[test]
    fn test_unsafe_private_ipv4_10() {
        let config = test_config(false);
        assert!(is_safe_url("http://10.0.0.1", &config).is_err());
        assert!(is_safe_url("https://10.255.255.254", &config).is_err());
    }

    #[test]
    fn test_unsafe_private_ipv4_172() {
        let config = test_config(false);
        assert!(is_safe_url("http://172.16.0.1", &config).is_err());
        assert!(is_safe_url("https://172.31.255.254", &config).is_err());
        // Edge cases: 172.15.x.x and 172.32.x.x are NOT private
        assert!(is_safe_url("http://172.15.0.1", &config).is_ok());
        assert!(is_safe_url("https://172.32.0.1", &config).is_ok());
    }

    #[test]
    fn test_unsafe_private_ipv4_192_168() {
        let config = test_config(false);
        assert!(is_safe_url("http://192.168.0.1", &config).is_err());
        assert!(is_safe_url("https://192.168.255.254", &config).is_err());
    }

    #[test]
    fn test_unsafe_private_ipv6_ula() {
        let config = test_config(false);
        assert!(is_safe_url("http://[fc00::1]", &config).is_err());
        assert!(is_safe_url("https://[fd12:3456::1]", &config).is_err());
    }

    #[test]
    fn test_unsafe_link_local_ipv4() {
        let config = test_config(false);
        assert!(is_safe_url("http://169.254.0.1", &config).is_err());
        assert!(is_safe_url("https://169.254.255.254", &config).is_err());
    }

    #[test]
    fn test_unsafe_link_local_ipv6() {
        let config = test_config(false);
        assert!(is_safe_url("http://[fe80::1]", &config).is_err());
        assert!(is_safe_url("https://[feb0::1]", &config).is_err());
    }

    #[test]
    fn test_unsafe_metadata_endpoints() {
        let config = test_config(false);
        assert!(is_safe_url("http://169.254.169.254", &config).is_err());
        assert!(is_safe_url("http://169.254.169.250", &config).is_err());
        assert!(is_safe_url("http://169.254.169.253", &config).is_err());
        // Even with allow_private_hosts=true, metadata endpoints are blocked
        let config_allow = test_config(true);
        assert!(is_safe_url("http://169.254.169.254", &config_allow).is_err());
    }

    #[test]
    fn test_unsafe_metadata_domains() {
        let config = test_config(false);
        assert!(is_safe_url("http://metadata.google.internal", &config).is_err());
        assert!(is_safe_url("http://metadata", &config).is_err());
        assert!(is_safe_url("http://metadata.azure.com", &config).is_err());
    }

    #[test]
    fn test_allow_private_hosts_bypasses_private_checks() {
        let config = test_config(true);
        assert!(is_safe_url("http://127.0.0.1", &config).is_ok());
        assert!(is_safe_url("http://10.0.0.1", &config).is_ok());
        assert!(is_safe_url("http://172.16.0.1", &config).is_ok());
        assert!(is_safe_url("http://192.168.1.1", &config).is_ok());
        assert!(is_safe_url("http://169.254.0.1", &config).is_ok());
        assert!(is_safe_url("http://[::1]", &config).is_ok());
        assert!(is_safe_url("http://[fc00::1]", &config).is_ok());
        assert!(is_safe_url("http://[fe80::1]", &config).is_ok());
    }

    #[test]
    fn test_allow_private_hosts_still_blocks_reserved_multicast() {
        let config = test_config(true);
        assert!(is_safe_url("http://224.0.0.1", &config).is_err()); // multicast
        assert!(is_safe_url("http://255.255.255.255", &config).is_err()); // broadcast
        assert!(is_safe_url("http://0.0.0.0", &config).is_err()); // unspecified
        assert!(is_safe_url("http://240.0.0.1", &config).is_err()); // Class E
    }

    #[test]
    fn test_invalid_scheme_rejected() {
        let config = test_config(false);
        assert!(is_safe_url("ftp://example.com", &config).is_err());
        assert!(is_safe_url("file:///etc/passwd", &config).is_err());
        assert!(is_safe_url("javascript:alert(1)", &config).is_err());
    }

    #[test]
    fn test_malformed_url_rejected() {
        let config = test_config(false);
        assert!(is_safe_url("not a url", &config).is_err());
        assert!(is_safe_url("http://", &config).is_err());
    }

    #[test]
    fn test_documentation_ips_allowed_by_default() {
        let config = test_config(false);
        // 192.0.2.0/24, 198.51.100.0/24, 203.0.113.0/24 are documentation (TEST-NET)
        // These are currently blocked by is_reserved_or_multicast (is_documentation)
        // This is intentional for safety; can be adjusted if needed.
        assert!(is_safe_url("http://192.0.2.1", &config).is_err());
        assert!(is_safe_url("http://198.51.100.1", &config).is_err());
        assert!(is_safe_url("http://203.0.113.1", &config).is_err());
    }

    #[test]
    fn test_ipv4_mapped_ipv6_loopback_blocked() {
        let config = test_config(false);
        assert!(is_safe_url("http://[::ffff:127.0.0.1]", &config).is_err());
        assert!(is_safe_url("http://[::ffff:10.0.0.1]", &config).is_err());
        assert!(is_safe_url("http://[::ffff:169.254.169.254]", &config).is_err());
    }

    #[test]
    fn test_ipv4_mapped_ipv6_public_allowed() {
        let config = test_config(false);
        assert!(is_safe_url("http://[::ffff:8.8.8.8]", &config).is_ok());
        assert!(is_safe_url("http://[2606:4700:4700::1111]", &config).is_ok());
    }

    #[test]
    fn test_nat64_embedded_ipv4_blocked() {
        let config = test_config(false);
        // 64:ff9b::7f00:1 embeds 127.0.0.1
        assert!(is_safe_url("http://[64:ff9b::7f00:1]", &config).is_err());
        // 64:ff9b::a00:1 embeds 10.0.0.1
        assert!(is_safe_url("http://[64:ff9b::a00:1]", &config).is_err());
        // 64:ff9b::808:808 embeds 8.8.8.8 and must stay allowed
        assert!(is_safe_url("http://[64:ff9b::808:808]", &config).is_ok());
    }

    #[test]
    fn test_ipv4_mapped_metadata_blocked_with_allow_private() {
        let config = test_config(true);
        assert!(is_safe_url("http://[::ffff:169.254.169.254]", &config).is_err());
        // Plain loopback is permitted when private hosts are explicitly allowed.
        assert!(is_safe_url("http://[::ffff:127.0.0.1]", &config).is_ok());
    }
}
