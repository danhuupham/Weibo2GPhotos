use std::time::{Duration, Instant};

use reqwest::header::{ACCEPT, HeaderValue, REFERER};
use w2g_core::credentials::LoginId;
use w2g_core::logging::log_debug;

use super::request::format_error_chain;
use super::throttle::extract_retry_after_from_headers;
use super::{WeiboClient, read_capped_text};
use crate::models::WeiboError;
use crate::personal_session::EXPIRED_HINT;
use crate::session::{
    VISITOR_CACHE_TTL_SECS, VISITOR_REFERER, VisitorCookieCache, WeiboSessionMode,
    apply_cookie_pairs_to_jar, current_epoch_seconds, load_visitor_cache, parse_visitor_jsonp,
    save_visitor_cache, target_cookie_domains,
};

#[derive(Debug, Default)]
pub(super) struct VisitorState {
    generation: u64,
    last_mint_at: Option<Instant>,
}

fn degrade_visitor_login_error(err: &WeiboError) -> WeiboError {
    WeiboError::visitor_restricted(format!(
        "{err} (visitor mode; configure WEIBO_COOKIE in the OS keyring if this content requires login)"
    ))
}

impl WeiboClient {
    pub(super) fn init_visitor_session(&self) -> Result<(), WeiboError> {
        if let Some(cached) = load_visitor_cache(&self.visitor_cache_path) {
            let domains = target_cookie_domains(&self.weibo_base_url, &self.search_base_url);
            let pairs = [
                ("SUB".to_owned(), cached.sub),
                ("SUBP".to_owned(), cached.subp),
            ];
            apply_cookie_pairs_to_jar(&self.cookie_jar, &pairs, &domains, Some(cached.expires_at));
            let mut state = w2g_core::lock_mutex(&self.visitor_state);
            state.generation = 1;
            state.last_mint_at = None;
            return Ok(());
        }

        let mut state = w2g_core::lock_mutex(&self.visitor_state);
        self.mint_and_persist_visitor_unlocked()?;
        state.generation = 1;
        state.last_mint_at = Some(Instant::now());
        Ok(())
    }

    fn mint_and_persist_visitor_unlocked(&self) -> Result<(), WeiboError> {
        let mut last_err: Option<WeiboError> = None;
        let mint_timeout = self.request_timeout.min(Duration::from_secs(10));

        for url in &self.visitor_urls {
            let send_res = self
                .http
                .post(url)
                .timeout(mint_timeout)
                .header(REFERER, HeaderValue::from_static(VISITOR_REFERER))
                .header(ACCEPT, HeaderValue::from_static("*/*"))
                .form(&[
                    ("cb", "visitor_gray_callback"),
                    ("tid", ""),
                    ("from", "weibo"),
                ])
                .send();

            let mut resp = match send_res {
                Ok(r) => r,
                Err(e) => {
                    last_err = Some(WeiboError::transport(
                        format!("genvisitor2 ({url}) failed: {}", format_error_chain(&e)),
                        e,
                    ));
                    continue;
                }
            };

            let status = resp.status();
            if !status.is_success() {
                last_err = Some(WeiboError::network_with(
                    format!("genvisitor2 ({url}) returned HTTP {}", status.as_u16()),
                    extract_retry_after_from_headers(resp.headers()),
                    Some(status.as_u16()),
                ));
                continue;
            }

            let body = match read_capped_text(&mut resp, &format!("genvisitor2 ({url})")) {
                Ok(text) => text,
                Err(e) => {
                    last_err = Some(e);
                    continue;
                }
            };

            match parse_visitor_jsonp(&body) {
                Ok(tokens) => {
                    let now_epoch = current_epoch_seconds();
                    let expires_at = now_epoch + VISITOR_CACHE_TTL_SECS;
                    let domains =
                        target_cookie_domains(&self.weibo_base_url, &self.search_base_url);
                    let pairs = [
                        ("SUB".to_owned(), tokens.sub.clone()),
                        ("SUBP".to_owned(), tokens.subp.clone()),
                    ];
                    apply_cookie_pairs_to_jar(&self.cookie_jar, &pairs, &domains, Some(expires_at));
                    let cache = VisitorCookieCache {
                        sub: tokens.sub,
                        subp: tokens.subp,
                        tid: tokens.tid,
                        minted_at: now_epoch,
                        expires_at,
                    };
                    if let Err(err) = save_visitor_cache(&self.visitor_cache_path, &cache) {
                        log_debug(
                            "weibo.session",
                            Some("visitor_cache_write_failed"),
                            &[],
                            &format!(
                                "Could not write visitor cache {}: {err}",
                                self.visitor_cache_path.display()
                            ),
                        );
                    }
                    log_debug(
                        "weibo.session",
                        Some("visitor_cookie_minted"),
                        &[],
                        "Minted Sina Visitor SUB/SUBP cookies.",
                    );
                    return Ok(());
                }
                Err(err) => {
                    last_err = Some(err);
                }
            }
        }

        Err(last_err.unwrap_or_else(|| {
            WeiboError::network("No Sina Visitor genvisitor2 endpoints configured")
        }))
    }

    pub(super) fn with_cookie_hint(login: Option<LoginId>, mut err: WeiboError) -> WeiboError {
        if let Some(id) = login
            && let WeiboError::LoginRequired { message, .. } = &mut err
        {
            id.set_rejected(true);
            message.push_str(". ");
            message.push_str(EXPIRED_HINT);
        }
        err
    }

    pub(super) fn execute_personal_read<T>(
        &self,
        mut op: impl FnMut() -> Result<T, WeiboError>,
        recover: impl FnOnce() -> Result<bool, WeiboError>,
    ) -> Result<T, WeiboError> {
        let gen_before = self.personal_recovery_generation();
        let login_before = self.login_id();
        let first_err = match op() {
            Ok(val) => return Ok(val),
            Err(err) if err.is_login_required() && self.keyring_session.is_some() => err,
            Err(err) => return Err(Self::with_cookie_hint(login_before, err)),
        };

        if !self.try_recover_after_challenge(gen_before, login_before, recover)? {
            return Err(Self::with_cookie_hint(login_before, first_err));
        }

        let next_login = self.login_id();
        match op() {
            Ok(val) => {
                if let Some(id) = next_login {
                    id.set_rejected(false);
                }
                Ok(val)
            }
            Err(err) => Err(Self::with_cookie_hint(next_login, err)),
        }
    }

    pub(super) fn execute_visitor_request<T>(
        &self,
        mut op: impl FnMut() -> Result<T, WeiboError>,
    ) -> Result<T, WeiboError> {
        if self.session_mode != WeiboSessionMode::Visitor {
            return self.execute_personal_read(op, || self.recover_personal_session_live());
        }

        let gen_before = w2g_core::lock_mutex(&self.visitor_state).generation;
        let first_err = match op() {
            Ok(val) => return Ok(val),
            Err(err) if err.is_login_required() => err,
            Err(err) => return Err(err),
        };

        let should_retry = {
            let mut state = w2g_core::lock_mutex(&self.visitor_state);
            if state.generation > gen_before {
                true
            } else if state
                .last_mint_at
                .is_none_or(|t| t.elapsed() >= self.visitor_remint_cooldown)
            {
                self.mint_and_persist_visitor_unlocked()?;
                state.generation += 1;
                state.last_mint_at = Some(Instant::now());
                true
            } else {
                false
            }
        };

        if !should_retry {
            return Err(degrade_visitor_login_error(&first_err));
        }

        match op() {
            Ok(val) => Ok(val),
            Err(err) if err.is_login_required() => Err(degrade_visitor_login_error(&err)),
            Err(err) => Err(err),
        }
    }
}
