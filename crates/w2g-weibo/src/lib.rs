//! First-party Weibo HTTP client, Sina CDN transport, automatic Visitor / `WEIBO_COOKIE` session manager, response parsers, and account tools.

#![forbid(unsafe_code)]
#![warn(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

pub mod cdn;
pub mod client;
pub mod feed;
pub mod find_uid;
pub mod friendship;
mod live_clip_gate;
pub mod models;
pub mod parser;
mod personal_session;
pub mod session;
pub mod shard_selector;
mod sso_renew;
#[cfg(test)]
mod sso_renew_tests;
pub mod user_parser;
pub mod weibo_follow;

pub use cdn::{LiveClipGate, MediaFetchError, ReqwestTransport};
pub use client::{
    DEFAULT_SINA_SSO_LOGIN_URL, DEFAULT_SSO_RENEW_COOLDOWN, DEFAULT_SSO_TRANSIENT_COOLDOWN,
    WeiboClient, WeiboClientBuilder,
};
pub use feed::{
    parse_all_groups_response, parse_group_timeline_response, select_latest_weibo_group,
};
pub use models::{
    FeedGroup, FeedPostSummary, FeedTimelinePage, ImageWallItem, ImageWallPage, Post, User,
    VerificationKind, WeiboError,
};
pub use parser::{clean_html_text, normalize_live_video_url, parse_post_str, parse_weibo_datetime};
pub use session::{
    DESKTOP_HOME_URL, ESSENTIAL_SINA_LOGIN_COOKIE_NAMES, ESSENTIAL_SINA_SSO_COOKIE_NAMES,
    ESSENTIAL_WEIBO_COOKIE_NAMES, NormalizedWeiboCookie, StorageCookie, VISITOR_CACHE_FILENAME,
    VisitorCookieCache, VisitorTokens, WeiboCookieJar, WeiboSessionMode, has_sina_sso_renewal,
    has_sina_sso_renewal_at, is_sina_login_domain, is_sina_sso_domain, is_weibo_domain,
    is_weibo_personal_domain, load_visitor_cache, normalize_weibo_cookie, parse_visitor_jsonp,
    parse_weibo_cookie_str, prepare_weibo_cookie_for_save, resolve_visitor_cache_path,
    resolve_weibo_cookie_with_store, save_visitor_cache,
};
pub use shard_selector::{ShardFailureKind, SinaShardSelector};
pub use user_parser::{
    parse_followers_count_str, parse_user_search_html, parse_user_search_str, parse_user_str,
};
pub use w2g_core::net::dns::{FastestIpResolver, PROBED_WEIBO_HOSTS};
pub use w2g_core::sina_cdn::DESKTOP_USER_AGENT;
