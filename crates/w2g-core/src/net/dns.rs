//! Shared [`reqwest::dns::Resolve`] adapter backed by [`FastestIpCache`].

use std::net::SocketAddr;
use std::time::Duration;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

use super::fastest_ip::{
    DEFAULT_PROBE_PORT, FASTEST_IP_CACHE_TTL, FASTEST_IP_PROBE_TIMEOUT, FastestIpCache,
};

/// Sina CDN and Weibo hosts whose DNS records are probed to pick the nearest POP.
pub const PROBED_WEIBO_HOSTS: [&str; 3] = [".sinaimg.cn", "video.weibo.com", "weibo.com"];

/// Google Photos upload and RPC hosts whose DNS records are probed to pick the nearest POP.
pub const PROBED_GOOGLE_HOSTS: [&str; 2] =
    ["photos.googleapis.com", "photosdata-pa.googleapis.com"];

/// Sina CDN thumbnail hosts probed by Desktop Studio and thumbnail fetchers.
pub const PROBED_SINA_CDN_HOSTS: [&str; 1] = [".sinaimg.cn"];

fn into_addrs(addrs: Vec<SocketAddr>) -> Addrs {
    Box::new(addrs.into_iter())
}

/// Custom [`reqwest::dns::Resolve`] that probes both IPv4 and IPv6 candidates concurrently for
/// configured hosts and orders the lowest-RTT addresses first while retaining slower fallbacks.
#[derive(Debug, Clone)]
pub struct FastestIpResolver {
    cache: FastestIpCache,
}

impl FastestIpResolver {
    /// Construct a resolver configured for [`PROBED_WEIBO_HOSTS`].
    #[must_use]
    pub fn for_weibo() -> Self {
        Self::with_config(
            PROBED_WEIBO_HOSTS
                .iter()
                .map(|host| (*host).to_owned())
                .collect(),
            DEFAULT_PROBE_PORT,
            FASTEST_IP_PROBE_TIMEOUT,
            FASTEST_IP_CACHE_TTL,
            "weibo.dns",
        )
    }

    /// Construct a resolver configured for [`PROBED_GOOGLE_HOSTS`].
    #[must_use]
    pub fn for_google_photos() -> Self {
        Self::with_config(
            PROBED_GOOGLE_HOSTS
                .iter()
                .map(|host| (*host).to_owned())
                .collect(),
            DEFAULT_PROBE_PORT,
            FASTEST_IP_PROBE_TIMEOUT,
            FASTEST_IP_CACHE_TTL,
            "rpc.dns",
        )
    }

    /// Construct a resolver configured for [`PROBED_SINA_CDN_HOSTS`].
    #[must_use]
    pub fn for_sina_cdn() -> Self {
        Self::with_config(
            PROBED_SINA_CDN_HOSTS
                .iter()
                .map(|host| (*host).to_owned())
                .collect(),
            DEFAULT_PROBE_PORT,
            FASTEST_IP_PROBE_TIMEOUT,
            FASTEST_IP_CACHE_TTL,
            "cdn.dns",
        )
    }

    /// Construct a resolver with custom probed hosts, probe port, probe timeout, cache TTL, and log source.
    #[must_use]
    pub fn with_config(
        probed_hosts: Vec<String>,
        probe_port: u16,
        probe_timeout: Duration,
        cache_ttl: Duration,
        log_src: &'static str,
    ) -> Self {
        Self {
            cache: FastestIpCache::new(probed_hosts, probe_port, probe_timeout, cache_ttl, log_src),
        }
    }
}

impl Resolve for FastestIpResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let fut = self.cache.resolve_async(name.as_str().to_owned());
        Box::pin(async move { Ok(into_addrs(fut.await?)) })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::io::{Read, Write};
    use std::net::{TcpListener, ToSocketAddrs};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn fastest_ip_resolver_probes_loopback_and_serves_cached_http() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let probe_hits = Arc::new(AtomicUsize::new(0));
        let probe_hits_srv = Arc::clone(&probe_hits);

        let srv = std::thread::spawn(move || {
            let mut http_hits = 0usize;
            while http_hits < 2 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                let mut buf = [0_u8; 512];
                match stream.read(&mut buf) {
                    Ok(0) => {
                        probe_hits_srv.fetch_add(1, Ordering::SeqCst);
                    }
                    Err(err)
                        if matches!(
                            err.kind(),
                            std::io::ErrorKind::WouldBlock
                                | std::io::ErrorKind::TimedOut
                                | std::io::ErrorKind::ConnectionReset
                        ) =>
                    {
                        probe_hits_srv.fetch_add(1, Ordering::SeqCst);
                    }
                    Ok(_) => {
                        http_hits += 1;
                        let _ = stream.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                        );
                    }
                    Err(_) => break,
                }
            }
        });

        let resolver = Arc::new(FastestIpResolver::with_config(
            vec!["localhost".to_owned()],
            port,
            Duration::from_millis(500),
            Duration::from_secs(60),
            "test.dns",
        ));
        let client = reqwest::blocking::Client::builder()
            .dns_resolver(Arc::clone(&resolver))
            .build()
            .unwrap();

        for _ in 0..2 {
            let resp = client
                .get(format!("http://localhost:{port}/"))
                .header("Connection", "close")
                .send()
                .unwrap();
            assert_eq!(resp.status().as_u16(), 200);
            assert_eq!(resp.text().unwrap(), "ok");
        }

        srv.join().unwrap();
        let localhost_ips: HashSet<_> = ("localhost", port)
            .to_socket_addrs()
            .unwrap()
            .map(|addr| addr.ip())
            .collect();
        let expected_probes = usize::from(localhost_ips.len() > 1);
        assert_eq!(probe_hits.load(Ordering::SeqCst), expected_probes);
    }
}
