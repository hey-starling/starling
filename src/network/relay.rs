//! Selects the team's relay without querying a public relay list.

use anyhow::{Result, anyhow, bail};
use iroh::RelayUrl;

pub const DEFAULT: &str = "https://relay.maxgent.cc";

/// The relay a team keeps: ours for a default or historical public configuration. Explicit self-hosted URLs stay as
/// given.
pub fn setting(configured: Option<&str>) -> &str {
    configured.filter(|url| !url.parse().is_ok_and(|url| is_official(&url))).unwrap_or(DEFAULT)
}

/// The relay to connect to for a team's configuration (see `setting`).
pub fn url(configured: Option<&str>) -> Result<RelayUrl> {
    let configured = setting(configured);
    let relay: RelayUrl = configured
        .parse()
        .map_err(|_| anyhow!("not a relay url: {configured} (expected e.g. https://relay.example.com)"))?;
    if !matches!(relay.scheme(), "http" | "https") || relay.host_str().is_none() {
        bail!("not a relay url: {configured} (expected e.g. https://relay.example.com)");
    }
    Ok(relay)
}

/// Official Reason origins and n0 relays, including fully qualified hostnames with a trailing dot.
pub fn is_official(relay: &RelayUrl) -> bool {
    let Some(host) = relay.host_str() else { return false };
    let host = host.trim_end_matches('.');
    host == "reasonmachines.com"
        || host.ends_with(".compute.reasonmachines.com")
        || host.ends_with(".relay.n0.iroh.link")
        || host.ends_with(".staging-relay.n0.iroh.link")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_and_historical_public_relays_use_our_service() {
        let default = url(None).unwrap();
        assert_eq!(default.as_str(), "https://relay.maxgent.cc/");
        for old in [
            "https://reasonmachines.com/network/",
            "https://relay-sfo1.compute.reasonmachines.com",
            "https://relay-fra1.compute.reasonmachines.com./",
            "https://use1-1.relay.n0.iroh.link./",
            "https://EUW-1.relay.n0.iroh.link",
            "https://use1-1.staging-relay.n0.iroh.link./",
        ] {
            assert!(is_official(&old.parse().unwrap()), "{old}");
            assert_eq!(setting(Some(old)), DEFAULT, "{old}");
            assert_eq!(url(Some(old)).unwrap(), default, "{old}");
        }
        assert_eq!(setting(None), DEFAULT);
    }

    #[test]
    fn explicit_self_hosted_relays_remain_distinct_from_official_names() {
        for custom in [
            "http://127.0.0.1:7842/",
            "https://relay.example.com/",
            "https://compute.reasonmachines.com/",
            "https://relay.n0.iroh.link/",
            "https://relay.compute.reasonmachines.com.example.org/",
            "https://reasonmachines.com.example.org/",
        ] {
            let parsed = custom.parse().unwrap();
            assert!(!is_official(&parsed), "{custom}");
            assert_eq!(setting(Some(custom)), custom);
            assert_eq!(url(Some(custom)).unwrap(), parsed);
        }
        for invalid in ["not a url", "file:///tmp/relay", "mailto:relay@example.com", "ftp://relay.example.com"] {
            assert!(url(Some(invalid)).is_err(), "{invalid}");
        }
    }
}
