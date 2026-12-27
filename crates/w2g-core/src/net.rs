//! Shared networking primitives behind the `net` feature: dual-stack TCP-RTT DNS resolution and redirect-safe Sina CDN fetching.

pub mod dns;
pub mod fastest_ip;
pub mod sina_cdn;

pub use dns::{FastestIpResolver, PROBED_GOOGLE_HOSTS, PROBED_SINA_CDN_HOSTS, PROBED_WEIBO_HOSTS};
pub use fastest_ip::{
    DEFAULT_PROBE_PORT, FAILED_PROBE_CACHE_TTL, FASTEST_IP_CACHE_TTL, FASTEST_IP_PROBE_TIMEOUT,
    FastestIpCache, ResolveFuture, rank_ips_with_probe,
};
pub use sina_cdn::{
    CDN_ATTEMPTS, CDN_MAX_BYTES, CDN_MAX_REDIRECTS, CDN_TIMEOUT_SECONDS, CdnClient, CdnError,
    ThumbSize, is_sina_redirect_allowed, sina_redirect_policy,
};
