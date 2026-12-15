//! Cached credential readiness probe for Weibo Visitor / `WEIBO_COOKIE` access and mobile `GP_AUTH_DATA`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::desktop::types::AuthStatusDto;
use w2g_core::paths::load_dotenv_into;
use w2g_gphotos::auth::validate_gp_auth_locally;
use w2g_weibo::session::{load_visitor_cache, parse_weibo_cookie_str, resolve_visitor_cache_path};

use crate::desktop::config_service::FileStamp;

const AUTH_CACHE_TTL: Duration = Duration::from_secs(60);

struct CachedAuthMeta {
    checked_at: Instant,
    env_stamp: FileStamp,
    visitor_stamp: FileStamp,
    auth: AuthStatusDto,
}

/// Probes local credential artifacts with file-stamp and TTL caching.
pub(crate) struct AuthProbe {
    app_home: PathBuf,
    cache: Mutex<Option<CachedAuthMeta>>,
}

impl AuthProbe {
    pub(crate) const fn new(app_home: PathBuf) -> Self {
        Self {
            app_home,
            cache: Mutex::new(None),
        }
    }

    pub(crate) fn invalidate(&self) {
        if let Ok(mut guard) = self.cache.lock() {
            *guard = None;
        }
    }

    pub(crate) fn check_cached(&self) -> AuthStatusDto {
        let env_path = self.app_home.join(".env");
        let visitor_path = resolve_visitor_cache_path(&self.app_home);
        let env_stamp = FileStamp::of(&env_path);
        let visitor_stamp = FileStamp::of(&visitor_path);
        let now = Instant::now();

        let guard = w2g_core::lock_mutex(&self.cache);
        if let Some(ref cached) = *guard
            && now.saturating_duration_since(cached.checked_at) < AUTH_CACHE_TTL
            && cached.env_stamp == env_stamp
            && cached.visitor_stamp == visitor_stamp
        {
            return cached.auth.clone();
        }
        drop(guard);

        let mut env_map: HashMap<String, String> = std::env::vars().collect();
        let _ = load_dotenv_into(&env_path, &mut env_map);

        let weibo_raw = env_map.get("WEIBO_COOKIE").map_or("", String::as_str);
        let (weibo_ok, weibo_detail) = match parse_weibo_cookie_str(weibo_raw) {
            Ok(Some(pairs)) => {
                let suffix = if pairs.len() == 1 { "" } else { "s" };
                (
                    true,
                    format!(
                        "Personal WEIBO_COOKIE configured ({} cookie{suffix})",
                        pairs.len()
                    ),
                )
            }
            Ok(None) => {
                if load_visitor_cache(&visitor_path).is_some() {
                    (
                        true,
                        "Visitor mode active (cached SUB/SUBP — optional WEIBO_COOKIE in .env)"
                            .to_owned(),
                    )
                } else {
                    (
                        true,
                        "Visitor mode ready (auto-minted on demand — optional WEIBO_COOKIE in .env)"
                            .to_owned(),
                    )
                }
            }
            Err(err) => (false, err.to_string()),
        };

        let gp_raw = env_map.get("GP_AUTH_DATA").map_or("", String::as_str);
        let (gp_auth_ok, gp_auth_detail) = validate_gp_auth_locally(gp_raw);

        let auth = AuthStatusDto {
            weibo_ok,
            weibo_detail,
            gp_auth_ok,
            gp_auth_detail,
        };
        let mut guard = w2g_core::lock_mutex(&self.cache);
        *guard = Some(CachedAuthMeta {
            checked_at: now,
            env_stamp,
            visitor_stamp,
            auth: auth.clone(),
        });
        auth
    }
}
