//! Offline synthetic demo artwork and simulated status helpers for [`crate::runtime::DesktopRuntime::demo`].

mod artwork;

pub use artwork::Artwork;

use w2g_db::demo::Scenario;

use crate::types::{
    AuthStatusDto, ConnectionStatus, CredentialSource, LiveWatchState, LiveWatchStatusDto,
};

/// Return simulated credential status for a synthetic offline demo scenario.
#[must_use]
pub fn auth_status(scenario: Scenario) -> AuthStatusDto {
    let (weibo, google) = match scenario {
        Scenario::Empty => (ConnectionStatus::Visitor, ConnectionStatus::Missing),
        Scenario::Errors => (ConnectionStatus::LoginRequired, ConnectionStatus::Expired),
        _ => (ConnectionStatus::Configured, ConnectionStatus::Configured),
    };
    let source = if scenario == Scenario::Empty {
        CredentialSource::Unset
    } else {
        CredentialSource::Explicit
    };
    AuthStatusDto {
        weibo_status: weibo,
        weibo_ok: scenario != Scenario::Errors,
        weibo_personal: scenario != Scenario::Empty,
        weibo_source: source,
        gp_auth_status: google,
        gp_auth_ok: google == ConnectionStatus::Configured,
        gp_auth_source: source,
        ..Default::default()
    }
}

/// Return simulated Live Feed Watch status for a synthetic offline demo scenario.
#[must_use]
pub fn watch_status(scenario: Scenario) -> LiveWatchStatusDto {
    if scenario == Scenario::Empty {
        return LiveWatchStatusDto::default();
    }
    LiveWatchStatusDto {
        enabled: true,
        interval_minutes: 30,
        state: if scenario == Scenario::Errors {
            LiveWatchState::AuthExpired
        } else {
            LiveWatchState::Watching
        },
        last_new_posts: 2,
        total_new_posts: 17,
        ..Default::default()
    }
}
