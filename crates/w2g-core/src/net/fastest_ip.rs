//! Dual-stack DNS resolution with concurrent TCP RTT probing, TTL caching, and a bounded background worker pool.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use crate::lock_mutex;
use crate::logging::{LogFieldValue, log_info};

/// Cache TTL for RTT-ranked address lists per host.
pub const FASTEST_IP_CACHE_TTL: Duration = Duration::from_mins(10);

/// Per-candidate TCP connect timeout while probing endpoint latency.
pub const FASTEST_IP_PROBE_TIMEOUT: Duration = Duration::from_millis(1000);

/// Cache TTL when every TCP probe fails across multiple candidates so fallback recovery stays fast.
pub const FAILED_PROBE_CACHE_TTL: Duration = Duration::from_secs(30);

/// Default TCP port used when probing candidate endpoint latencies.
pub const DEFAULT_PROBE_PORT: u16 = 443;

const MAX_PROBES_PER_FAMILY: usize = 3;
const FAST_BAND_MARGIN: Duration = Duration::from_millis(50);
const DNS_WORKER_THREADS: usize = 4;

type ResolveTask = Box<dyn FnOnce() + Send + 'static>;

fn dns_worker_sender() -> &'static mpsc::Sender<ResolveTask> {
    static POOL: OnceLock<mpsc::Sender<ResolveTask>> = OnceLock::new();
    POOL.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<ResolveTask>();
        let shared_rx = Arc::new(Mutex::new(rx));
        for idx in 0..DNS_WORKER_THREADS {
            let rx_clone = Arc::clone(&shared_rx);
            let _ = std::thread::Builder::new()
                .name(format!("w2g-dns-{idx}"))
                .spawn(move || {
                    loop {
                        let task = {
                            let guard = lock_mutex(&rx_clone);
                            guard.recv()
                        };
                        match task {
                            Ok(job) => job(),
                            Err(_) => break,
                        }
                    }
                });
        }
        tx
    })
}

fn normalize_host(host: &str) -> String {
    host.trim().trim_end_matches('.').to_ascii_lowercase()
}

fn parse_ip_literal(host: &str) -> Option<IpAddr> {
    let trimmed = host.trim();
    let stripped = trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(trimmed);
    stripped.parse::<IpAddr>().ok()
}

const fn resolve_ttl_for(best_found: bool, addr_count: usize, cache_ttl: Duration) -> Duration {
    if !best_found && addr_count > 1 {
        if FAILED_PROBE_CACHE_TTL.as_nanos() < cache_ttl.as_nanos() {
            FAILED_PROBE_CACHE_TTL
        } else {
            cache_ttl
        }
    } else {
        cache_ttl
    }
}

#[derive(Debug, Clone)]
struct CachedResolution {
    addrs: Vec<SocketAddr>,
    expires_at: Instant,
}

#[derive(Debug)]
struct CacheInner {
    probed_hosts: Vec<String>,
    probe_port: u16,
    probe_timeout: Duration,
    cache_ttl: Duration,
    log_src: &'static str,
    cache: Mutex<HashMap<String, CachedResolution>>,
    in_flight: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

impl CacheInner {
    fn is_probed_host(&self, host_lower: &str) -> bool {
        self.probed_hosts.iter().any(|rule| {
            if let Some(suffix) = rule.strip_prefix('.') {
                host_lower == suffix
                    || host_lower
                        .strip_suffix(rule.as_str())
                        .is_some_and(|prefix| !prefix.is_empty())
            } else {
                host_lower == rule
            }
        })
    }

    fn cached_addrs(&self, host_lower: &str, now: Instant) -> Option<Vec<SocketAddr>> {
        let guard = lock_mutex(&self.cache);
        guard
            .get(host_lower)
            .filter(|entry| now < entry.expires_at)
            .map(|entry| entry.addrs.clone())
    }

    fn host_lock(&self, host_lower: &str) -> Arc<Mutex<()>> {
        let mut guard = lock_mutex(&self.in_flight);
        Arc::clone(
            guard
                .entry(host_lower.to_owned())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    /// Drop the in-flight entry once resolution finished, but only while it
    /// is still the exact lock we resolved under (a peer may have replaced it).
    fn remove_in_flight_if_same(&self, host_lower: &str, expected: &Arc<Mutex<()>>) {
        let mut guard = lock_mutex(&self.in_flight);
        if guard
            .get(host_lower)
            .is_some_and(|current| Arc::ptr_eq(current, expected))
        {
            guard.remove(host_lower);
        }
    }

    /// Insert a resolution, pruning expired entries so the map stays bounded
    /// by live hosts instead of every host ever seen.
    fn insert_cached(&self, host_lower: &str, entry: CachedResolution) {
        let mut guard = lock_mutex(&self.cache);
        let now = Instant::now();
        guard.retain(|_, existing| now < existing.expires_at);
        guard.insert(host_lower.to_owned(), entry);
    }
}

/// Pure-`std` dual-stack TCP RTT probe and TTL cache shared across HTTP client DNS resolvers.
#[derive(Debug, Clone)]
pub struct FastestIpCache {
    inner: Arc<CacheInner>,
}

impl FastestIpCache {
    /// Construct a cache probing `probed_hosts` (exact hostnames or `.suffix` domain rules) on
    /// `probe_port` with `probe_timeout` and `cache_ttl`, logging selections under `log_src`.
    #[must_use]
    pub fn new(
        probed_hosts: Vec<String>,
        probe_port: u16,
        probe_timeout: Duration,
        cache_ttl: Duration,
        log_src: &'static str,
    ) -> Self {
        let normalized_hosts = probed_hosts
            .into_iter()
            .map(|h| normalize_host(&h))
            .filter(|h| !h.is_empty())
            .collect();
        Self {
            inner: Arc::new(CacheInner {
                probed_hosts: normalized_hosts,
                probe_port,
                probe_timeout,
                cache_ttl,
                log_src,
                cache: Mutex::new(HashMap::new()),
                in_flight: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// Return `true` when `host` matches one of the configured exact or `.suffix` probe rules.
    #[must_use]
    pub fn is_probed_host(&self, host: &str) -> bool {
        let host_lower = normalize_host(host);
        self.inner.is_probed_host(&host_lower)
    }

    /// Resolve `host` synchronously, probing and caching ranked socket addresses when `host`
    /// matches `probed_hosts`.
    ///
    /// # Errors
    /// Returns [`io::Error`] if OS DNS lookup fails or yields no addresses.
    pub fn resolve_host_blocking(&self, host: &str) -> io::Result<Vec<SocketAddr>> {
        if let Some(ip) = parse_ip_literal(host) {
            return Ok(vec![SocketAddr::new(ip, 0)]);
        }
        let key = normalize_host(host);
        if !self.inner.is_probed_host(&key) {
            return resolve_system_addrs(host, 0);
        }

        if let Some(cached) = self.inner.cached_addrs(&key, Instant::now()) {
            return Ok(cached);
        }

        let host_mutex = self.inner.host_lock(&key);
        let _host_guard = lock_mutex(&host_mutex);

        if let Some(cached) = self.inner.cached_addrs(&key, Instant::now()) {
            return Ok(cached);
        }

        let resolved = match resolve_system_addrs(host, self.inner.probe_port) {
            Ok(resolved) => resolved,
            Err(err) => {
                self.inner.remove_in_flight_if_same(&key, &host_mutex);
                return Err(err);
            }
        };
        let ips: Vec<IpAddr> = resolved.into_iter().map(|addr| addr.ip()).collect();

        let probe_port = self.inner.probe_port;
        let probe_timeout = self.inner.probe_timeout;
        let (ranked_ips, best) = rank_ips_with_probe(&ips, MAX_PROBES_PER_FAMILY, |ip| {
            tcp_probe_rtt(SocketAddr::new(ip, probe_port), probe_timeout)
        });
        let addrs: Vec<SocketAddr> = ranked_ips
            .into_iter()
            .map(|ip| SocketAddr::new(ip, 0))
            .collect();

        let ttl = resolve_ttl_for(best.is_some(), addrs.len(), self.inner.cache_ttl);
        let expires_at = Instant::now() + ttl;
        self.inner.insert_cached(
            &key,
            CachedResolution {
                addrs: addrs.clone(),
                expires_at,
            },
        );
        self.inner.remove_in_flight_if_same(&key, &host_mutex);

        if let Some((best_ip, best_rtt)) = best {
            let rtt_ms = i64::try_from(best_rtt.as_millis()).unwrap_or(i64::MAX);
            log_info(
                self.inner.log_src,
                Some("fastest_ip_selected"),
                &[
                    ("host", LogFieldValue::Str(key.clone())),
                    ("ip", LogFieldValue::Str(best_ip.to_string())),
                    ("rtt_ms", LogFieldValue::Int(rtt_ms)),
                    (
                        "candidates",
                        LogFieldValue::Int(i64::try_from(addrs.len()).unwrap_or(i64::MAX)),
                    ),
                ],
                &format!(
                    "Selected fastest IP {best_ip} for {key} ({rtt_ms}ms TCP RTT across {} candidate(s)).",
                    addrs.len()
                ),
            );
        }

        Ok(addrs)
    }

    /// Resolve `host` asynchronously without blocking the caller's async reactor thread.
    ///
    /// IP literals and fresh cached probed hosts complete immediately without dispatching onto
    /// the bounded background DNS worker pool.
    #[must_use]
    pub fn resolve_async(&self, host: String) -> ResolveFuture {
        if let Some(ip) = parse_ip_literal(&host) {
            return ResolveFuture {
                state: ResolveFutureState::Ready(Some(Ok(vec![SocketAddr::new(ip, 0)]))),
            };
        }
        let key = normalize_host(&host);
        if self.inner.is_probed_host(&key)
            && let Some(cached) = self.inner.cached_addrs(&key, Instant::now())
        {
            return ResolveFuture {
                state: ResolveFutureState::Ready(Some(Ok(cached))),
            };
        }

        let cache = self.clone();
        let state = Arc::new(Mutex::new(PendingResolve {
            result: None,
            waker: None,
        }));
        let worker_state = Arc::clone(&state);
        let fallback_host = host.clone();
        let send_res = dns_worker_sender().send(Box::new(move || {
            let res = cache.resolve_host_blocking(&host);
            let waker = {
                let mut guard = lock_mutex(&worker_state);
                guard.result = Some(res);
                guard.waker.take()
            };
            if let Some(w) = waker {
                w.wake();
            }
        }));

        if send_res.is_ok() {
            ResolveFuture {
                state: ResolveFutureState::Pending(state),
            }
        } else {
            let fallback = self.resolve_host_blocking(&fallback_host);
            ResolveFuture {
                state: ResolveFutureState::Ready(Some(fallback)),
            }
        }
    }
}

#[derive(Debug)]
struct PendingResolve {
    result: Option<io::Result<Vec<SocketAddr>>>,
    waker: Option<Waker>,
}

#[derive(Debug)]
enum ResolveFutureState {
    Ready(Option<io::Result<Vec<SocketAddr>>>),
    Pending(Arc<Mutex<PendingResolve>>),
}

/// Future completing when a cached or background-probed DNS resolution finishes.
#[derive(Debug)]
pub struct ResolveFuture {
    state: ResolveFutureState,
}

impl Future for ResolveFuture {
    type Output = io::Result<Vec<SocketAddr>>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match &mut self.state {
            ResolveFutureState::Ready(slot) => Poll::Ready(slot.take().unwrap_or_else(|| {
                Err(io::Error::other(
                    "DNS resolve future polled after completion",
                ))
            })),
            ResolveFutureState::Pending(pending) => {
                let mut guard = lock_mutex(pending);
                if let Some(res) = guard.result.take() {
                    return Poll::Ready(res);
                }
                guard.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

fn resolve_system_addrs(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    let addrs: Vec<SocketAddr> = (host, port).to_socket_addrs()?.collect();
    if addrs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("no addresses resolved for {host}"),
        ));
    }
    Ok(addrs)
}

fn tcp_probe_rtt(addr: SocketAddr, timeout: Duration) -> Option<Duration> {
    let started = Instant::now();
    let stream = TcpStream::connect_timeout(&addr, timeout).ok()?;
    let rtt = started.elapsed();
    drop(stream);
    Some(rtt)
}

fn select_probe_candidates(unique: &[IpAddr], max_per_family: usize) -> (Vec<IpAddr>, Vec<IpAddr>) {
    let per_family = max_per_family.max(1);
    let mut v4_count = 0usize;
    let mut v6_count = 0usize;
    let mut to_probe = Vec::new();
    let mut unprobed = Vec::new();

    for &ip in unique {
        if ip.is_ipv6() {
            if v6_count < per_family {
                v6_count += 1;
                to_probe.push(ip);
            } else {
                unprobed.push(ip);
            }
        } else if v4_count < per_family {
            v4_count += 1;
            to_probe.push(ip);
        } else {
            unprobed.push(ip);
        }
    }

    (to_probe, unprobed)
}

/// Probe up to `max_per_family` IPv4 and `max_per_family` IPv6 addresses concurrently and order
/// candidates with the fastest reachable band first, keeping unprobed/slower IPs as fallbacks.
pub fn rank_ips_with_probe<F>(
    addrs: &[IpAddr],
    max_per_family: usize,
    probe: F,
) -> (Vec<IpAddr>, Option<(IpAddr, Duration)>)
where
    F: Fn(IpAddr) -> Option<Duration> + Sync,
{
    let mut seen = HashSet::new();
    let mut unique = Vec::with_capacity(addrs.len());
    for &ip in addrs {
        if seen.insert(ip) {
            unique.push(ip);
        }
    }
    if unique.len() <= 1 {
        return (unique, None);
    }

    let (to_probe, unprobed) = select_probe_candidates(&unique, max_per_family);
    let reachable_mutex = Mutex::new(Vec::with_capacity(to_probe.len()));

    std::thread::scope(|scope| {
        let probe_ref = &probe;
        let reachable_ref = &reachable_mutex;
        for ip in to_probe {
            scope.spawn(move || {
                if let Some(rtt) = probe_ref(ip) {
                    lock_mutex(reachable_ref).push((ip, rtt));
                }
            });
        }
    });

    let mut reachable = std::mem::take(&mut *lock_mutex(&reachable_mutex));
    if reachable.is_empty() {
        return (unique, None);
    }

    reachable.sort_by_key(|&(ip, rtt)| (rtt, ip.is_ipv6()));
    let (best_ip, best_rtt) = reachable[0];
    let best_is_v6 = best_ip.is_ipv6();
    let fast_cutoff = best_rtt
        .saturating_mul(2)
        .max(best_rtt.saturating_add(FAST_BAND_MARGIN));

    let mut ordered = Vec::with_capacity(unique.len());
    let split = reachable.partition_point(|&(_, rtt)| rtt <= fast_cutoff);
    let (fast, slow) = reachable.split_at(split);
    ordered.extend(fast.iter().map(|&(ip, _)| ip));
    let slow_reachable: Vec<IpAddr> = slow.iter().map(|&(ip, _)| ip).collect();
    for &ip in &unprobed {
        if ip.is_ipv6() == best_is_v6 {
            ordered.push(ip);
        }
    }
    ordered.extend(slow_reachable);
    for &ip in &unprobed {
        if ip.is_ipv6() != best_is_v6 {
            ordered.push(ip);
        }
    }

    (ordered, Some((best_ip, best_rtt)))
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn v4(last_octet: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(172, 217, 112, last_octet))
    }

    fn v6(last_seg: u16) -> IpAddr {
        IpAddr::V6(Ipv6Addr::new(
            0x2607, 0xf8b0, 0x4002, 0xc11, 0, 0, 0, last_seg,
        ))
    }

    fn noop_waker() -> Waker {
        Waker::noop().clone()
    }

    #[test]
    fn rank_ips_prefers_fastest_family_and_keeps_slower_family_as_fallback() {
        let candidates = vec![
            v6(1),
            v6(2),
            v6(3),
            v6(4),
            v4(4),
            v4(5),
            v4(6),
            v4(7),
            v4(8),
        ];
        let (ranked, best) = rank_ips_with_probe(&candidates, 3, |ip| match ip {
            ip if ip == v6(1) => Some(Duration::from_millis(225)),
            ip if ip == v6(2) => Some(Duration::from_millis(226)),
            ip if ip == v6(3) => Some(Duration::from_millis(227)),
            ip if ip == v4(4) => Some(Duration::from_millis(29)),
            ip if ip == v4(5) => Some(Duration::from_millis(25)),
            ip if ip == v4(6) => Some(Duration::from_millis(27)),
            other => panic!("unexpected probe for {other}"),
        });

        assert_eq!(best, Some((v4(5), Duration::from_millis(25))));
        assert_eq!(
            ranked,
            vec![
                v4(5),
                v4(6),
                v4(4),
                v4(7),
                v4(8),
                v6(1),
                v6(2),
                v6(3),
                v6(4),
            ]
        );
    }

    #[test]
    fn rank_ips_drops_unreachable_and_falls_back_when_all_fail() {
        let candidates = vec![v6(1), v6(2), v4(4), v4(5)];
        let (ranked_partial, best_partial) = rank_ips_with_probe(&candidates, 3, |ip| {
            if ip.is_ipv6() {
                None
            } else if ip == v4(4) {
                Some(Duration::from_millis(20))
            } else {
                Some(Duration::from_millis(24))
            }
        });
        assert_eq!(best_partial, Some((v4(4), Duration::from_millis(20))));
        assert_eq!(ranked_partial, vec![v4(4), v4(5)]);

        let (ranked_none, best_none) = rank_ips_with_probe(&candidates, 3, |_| None);
        assert_eq!(best_none, None);
        assert_eq!(ranked_none, candidates);
    }

    #[test]
    fn rank_ips_deduplicates_and_skips_probe_for_single_ip() {
        let probes = AtomicUsize::new(0);
        let candidates = vec![v4(10), v4(10), v4(10)];
        let (ranked, best) = rank_ips_with_probe(&candidates, 3, |_| {
            probes.fetch_add(1, Ordering::SeqCst);
            Some(Duration::from_millis(10))
        });

        assert_eq!(probes.load(Ordering::SeqCst), 0);
        assert_eq!(best, None);
        assert_eq!(ranked, vec![v4(10)]);
    }

    #[test]
    fn probed_host_matches_exact_and_suffix_rules_safely() {
        let cache = FastestIpCache::new(
            vec![
                ".sinaimg.cn".to_owned(),
                "video.weibo.com".to_owned(),
                "weibo.com".to_owned(),
            ],
            DEFAULT_PROBE_PORT,
            FASTEST_IP_PROBE_TIMEOUT,
            FASTEST_IP_CACHE_TTL,
            "test.dns",
        );

        assert!(cache.is_probed_host("wx1.sinaimg.cn"));
        assert!(cache.is_probed_host("wx1.sinaimg.cn."));
        assert!(cache.is_probed_host("WX4.SINAIMG.CN"));
        assert!(cache.is_probed_host("livephoto.us.sinaimg.cn"));
        assert!(cache.is_probed_host("sinaimg.cn"));
        assert!(cache.is_probed_host("video.weibo.com"));
        assert!(cache.is_probed_host("weibo.com"));

        assert!(!cache.is_probed_host("evil-sinaimg.cn"));
        assert!(!cache.is_probed_host("wx1.sinaimg.cn.example.com"));
        assert!(!cache.is_probed_host("m.weibo.com"));
        assert!(!cache.is_probed_host("example.com"));
    }

    #[test]
    fn failed_multi_ip_probe_uses_short_cache_ttl() {
        assert_eq!(
            resolve_ttl_for(false, 2, FASTEST_IP_CACHE_TTL),
            FAILED_PROBE_CACHE_TTL
        );
        assert_eq!(
            resolve_ttl_for(false, 4, Duration::from_secs(10)),
            Duration::from_secs(10)
        );
        assert_eq!(
            resolve_ttl_for(true, 4, FASTEST_IP_CACHE_TTL),
            FASTEST_IP_CACHE_TTL
        );
        assert_eq!(
            resolve_ttl_for(false, 1, FASTEST_IP_CACHE_TTL),
            FASTEST_IP_CACHE_TTL
        );
    }

    #[test]
    fn ip_literals_resolve_synchronously_without_spawning_workers() {
        let cache = FastestIpCache::new(
            vec![".sinaimg.cn".to_owned()],
            DEFAULT_PROBE_PORT,
            FASTEST_IP_PROBE_TIMEOUT,
            FASTEST_IP_CACHE_TTL,
            "test.dns",
        );
        let waker = noop_waker();
        let mut cx = Context::from_waker(&waker);

        let mut fut_v4 = cache.resolve_async("127.0.0.1".to_owned());
        let Poll::Ready(Ok(addrs_v4)) = Pin::new(&mut fut_v4).poll(&mut cx) else {
            panic!("IPv4 literal must resolve immediately");
        };
        assert_eq!(
            addrs_v4,
            vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)]
        );

        let mut fut_v6 = cache.resolve_async("[::1]".to_owned());
        let Poll::Ready(Ok(addrs_v6)) = Pin::new(&mut fut_v6).poll(&mut cx) else {
            panic!("bracketed IPv6 literal must resolve immediately");
        };
        assert_eq!(
            addrs_v6,
            vec![SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0)]
        );
    }

    #[test]
    fn in_flight_entry_removed_and_expired_cache_pruned_on_insert() {
        let cache = FastestIpCache::new(
            vec![".example.com".to_owned()],
            443,
            Duration::from_millis(10),
            Duration::from_secs(60),
            "test",
        );
        let inner = &cache.inner;

        let lock = inner.host_lock("a.example.com");
        assert!(lock_mutex(&inner.in_flight).contains_key("a.example.com"));
        inner.remove_in_flight_if_same("a.example.com", &lock);
        assert!(lock_mutex(&inner.in_flight).is_empty());

        // Removing with a different lock instance must not drop a live entry.
        let lock_a = inner.host_lock("a.example.com");
        let lock_b = inner.host_lock("b.example.com");
        inner.remove_in_flight_if_same("a.example.com", &lock_b);
        assert!(lock_mutex(&inner.in_flight).contains_key("a.example.com"));
        drop(lock_a);

        // Expired entries are pruned on insert; live entries are retained.
        inner.insert_cached(
            "old.example.com",
            CachedResolution {
                addrs: Vec::new(),
                expires_at: Instant::now()
                    .checked_sub(Duration::from_secs(1))
                    .unwrap_or_else(Instant::now),
            },
        );
        inner.insert_cached(
            "new.example.com",
            CachedResolution {
                addrs: Vec::new(),
                expires_at: Instant::now() + Duration::from_secs(60),
            },
        );
        let (has_old, has_new) = {
            let guard = lock_mutex(&inner.cache);
            (
                guard.contains_key("old.example.com"),
                guard.contains_key("new.example.com"),
            )
        };
        assert!(!has_old);
        assert!(has_new);
    }
}
