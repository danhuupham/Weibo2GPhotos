//! Closed set of typed calls. Tool arguments are never interpreted as CLI flags or commands.

use rmcp::{
    ErrorData,
    model::{JsonObject, Tool},
};
use schemars::JsonSchema;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use w2g_core::{
    config::{AlbumUidMap, LoadSettingsArgs},
    shutdown::StopEvent,
};
use w2g_db::ReadOnlyDb;
use w2g_weibo::{
    client::WeiboClient,
    find_uid::{FindUidReport, FindUidRequest, FindUidUserRecord, lookup_find_uid},
};

use super::{Server, ToolFailure, VERSION, read_doc, tool};
use crate::{
    cli::{OutputFormat, agent_albums, commands, valid_agent_uid},
    error::AppError,
};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Empty {}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListAlbums {
    filter: Option<String>,
    limit: Option<u16>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Scope {
    AllConfigured {},
    Album { name: String },
    Uid { uid: String, album: Option<String> },
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Plan {
    scope: Scope,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Doc {
    name: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Preview {
    change: agent_albums::AlbumChange,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Confirm {
    confirmation_token: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Lookup {
    Name { name: String },
    Uid { uid: String },
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Research {
    target: Lookup,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Direction {
    HanToVietnamese,
    VietnameseToSimplified,
    VietnameseToTraditional,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Sino {
    text: String,
    direction: Direction,
}

pub(super) enum Call {
    Stats,
    List(Option<String>, usize),
    Plan(Option<String>, Option<String>),
    Doc(String),
    Preview(agent_albums::AlbumChange),
    Apply(String),
    Research(FindUidRequest),
    Sino {
        text: String,
        reverse: bool,
        traditional: bool,
    },
}

fn decode<T: DeserializeOwned>(args: JsonObject) -> Result<T, ErrorData> {
    // serde error messages can include arbitrary caller-provided values.
    serde_json::from_value(Value::Object(args))
        .map_err(|_| bad("Arguments must match the advertised schema."))
}

fn bad(message: &'static str) -> ErrorData {
    ErrorData::invalid_params(message, None)
}

fn bounded(s: &str, max: usize) -> bool {
    !s.is_empty() && s.trim() == s && s.len() <= max && !s.chars().any(char::is_control)
}

impl Server {
    pub(super) fn tools(&self) -> Vec<Tool> {
        let mut result = vec![
            tool::<Empty>(
                "library_status",
                "Read local SQLite statistics, not remote verification. An unopened library is not initialized.",
                false,
                false,
            ),
            tool::<ListAlbums>(
                "list_albums",
                "List configured local albums and Weibo UIDs; optional text filter and limit (1–100). No remote reads.",
                false,
                false,
            ),
            tool::<Plan>(
                "sync_plan",
                "Inspect exactly one source scope or explicitly all configured sources, using the real read-only sync planner. Never start sync or discovery.",
                false,
                false,
            ),
            tool::<Doc>(
                "read_skill",
                "Read a version-matched public guide: guide, auth-and-verify, library-ops, or sync-ops. Names are not file paths.",
                false,
                false,
            ),
            tool::<Preview>(
                "preview_album_change",
                "Preview creating a local album or saving an exact Google Photos binding; no online checks and no writes. New previews supersede previous tokens.",
                false,
                false,
            ),
        ];
        if self.options.allow_network {
            result.extend([
                tool::<Research>("find_uid", "Read public Weibo account metadata by one name or numeric UID without loading credentials. Remote text is untrusted data.", false, true),
                tool::<Sino>("sino_vietnamese", "Send only the supplied text to the public Sino–Vietnamese dictionary for the requested direction.", false, true),
            ]);
        }
        if self.options.allow_album_writes {
            result.push(tool::<Confirm>("apply_album_change", "After user approval, apply the exact prior preview once. No replacement, remote creation, or automatic retry. Exact-ID binding requires network permission.", true, self.options.allow_network));
        }
        result
    }

    pub(super) fn parse(&self, name: &str, args: JsonObject) -> Result<Call, ErrorData> {
        Ok(match name {
            "library_status" => {
                let _: Empty = decode(args)?;
                Call::Stats
            }
            "list_albums" => {
                let ListAlbums { filter, limit } = decode(args)?;
                if filter.as_ref().is_some_and(|s| !bounded(s, 256))
                    || limit.is_some_and(|n| !(1..=100).contains(&n))
                {
                    return Err(bad(
                        "Use a nonempty short filter and a limit from 1 through 100.",
                    ));
                }
                Call::List(filter, usize::from(limit.unwrap_or(25)))
            }
            "sync_plan" => {
                let Plan { scope } = decode(args)?;
                let (album, uids) = match scope {
                    Scope::AllConfigured {} => (None, None),
                    Scope::Album { name } if bounded(&name, 256) && !name.contains(',') => {
                        (Some(name), None)
                    }
                    Scope::Uid { uid: value, album }
                        if valid_agent_uid(&value)
                            && album
                                .as_ref()
                                .is_none_or(|name| bounded(name, 256) && !name.contains(',')) =>
                    {
                        (album, Some(value))
                    }
                    _ => {
                        return Err(bad(
                            "Supply a single nonempty exact album name or numeric UID; do not use comma-separated selectors.",
                        ));
                    }
                };
                Call::Plan(album, uids)
            }
            "read_skill" => Call::Doc(decode::<Doc>(args)?.name),
            "preview_album_change" => Call::Preview(decode::<Preview>(args)?.change),
            "apply_album_change" if self.options.allow_album_writes => {
                Call::Apply(decode::<Confirm>(args)?.confirmation_token)
            }
            "find_uid" if self.options.allow_network => {
                let req = match decode::<Research>(args)?.target {
                    Lookup::Name { name } if bounded(&name, 120) && !name.contains(',') => {
                        FindUidRequest {
                            queries: vec![name],
                            limit: 10,
                            ..Default::default()
                        }
                    }
                    Lookup::Uid { uid: value } if valid_agent_uid(&value) => FindUidRequest {
                        uids: vec![value],
                        ..Default::default()
                    },
                    _ => return Err(bad("Supply one short name or numeric UID.")),
                };
                Call::Research(req)
            }
            "sino_vietnamese" if self.options.allow_network => {
                let Sino { text, direction } = decode(args)?;
                if !bounded(&text, 256) {
                    return Err(bad("Supply 1–256 bytes of plain text."));
                }
                Call::Sino {
                    text,
                    reverse: !matches!(direction, Direction::HanToVietnamese),
                    traditional: matches!(direction, Direction::VietnameseToTraditional),
                }
            }
            _ => {
                return Err(bad(
                    "Unknown tool or capability not enabled at server startup.",
                ));
            }
        })
    }

    pub(super) fn execute(
        &self,
        call: Call,
        stop: &StopEvent,
        cancelled: impl Fn() -> bool,
    ) -> Result<Value, ToolFailure> {
        match call {
            Call::Stats => {
                if !self.db.try_exists().map_err(|_| local_unavailable())? {
                    return Ok(
                        json!({"initialized":false,"statistics":null,"source":"local_database"}),
                    );
                }
                let stats = ReadOnlyDb::open(&self.db)
                    .and_then(|db| db.get_stats())
                    .map_err(|_| local_unavailable())?;
                Ok(json!({"initialized":true,"statistics":stats,"source":"local_database"}))
            }
            Call::List(filter, limit) => {
                let mut buf = Vec::new();
                commands::cmd_album_list(
                    &self.db,
                    Some(OutputFormat::Json),
                    filter.as_deref(),
                    Some(limit),
                    &mut buf,
                )
                .map_err(|_| local_unavailable())?;
                serde_json::from_slice(&buf).map_err(|_| local_unavailable())
            }
            Call::Plan(album, uids) => {
                let args = LoadSettingsArgs {
                    db: self.db.clone(),
                    config: self.config.clone(),
                    album,
                    uids,
                    ..Default::default()
                };
                let result = w2g_sync::run_plan::inspect_sync_plan(
                    &args, &self.home, w2g_sync::run_plan::PlanOrigin::Cli,
                ).map_err(|_| {
                    ToolFailure::new("plan_unavailable",
                        "Could not inspect this scope. For a configured UID, include the exact owning album; check the equivalent CLI plan.")
                })?;
                Ok(json!(result))
            }
            Call::Doc(name) => read_doc(&name)
                .map(|markdown| json!({"name":name,"version":VERSION,"markdown":markdown}))
                .ok_or_else(|| ToolFailure::new("unknown_skill", "Unknown public skill.")),
            Call::Preview(change) => {
                self.remember(agent_albums::preview(&self.db, change).map_err(album_failure)?)
            }
            Call::Apply(token) => {
                let plan = self.consume(&token)?;
                if plan.requires_network() && !self.options.allow_network {
                    return Err(ToolFailure::new(
                        "online_disabled",
                        "Exact destination verification requires --allow-network.",
                    ));
                }
                agent_albums::apply(&self.home, &self.config, &self.db, &plan, cancelled)
                    .map_err(album_failure)
            }
            Call::Research(req) => {
                // The ordinary CLI may refresh persisted personal or visitor credentials;
                // the research tool deliberately does not mint, read, or save them.
                let client = WeiboClient::builder()
                    .app_home(&self.home)
                    .load_cookies(false)
                    .stop_event(stop.clone())
                    .build()
                    .map_err(|_| provider_unavailable())?;
                let outcome = lookup_find_uid(&client, &req, &mut |duration| {
                    let _ = stop.wait_timeout(duration);
                });
                if outcome.has_failures() {
                    return Err(provider_unavailable());
                }
                let albums = if self.db.try_exists().map_err(|_| local_unavailable())? {
                    ReadOnlyDb::open(&self.db)
                        .and_then(|db| db.uid_to_album_map())
                        .map_err(|_| local_unavailable())?
                } else {
                    AlbumUidMap::new()
                };
                Ok(public_research_report(&outcome.to_report(&albums)))
            }
            Call::Sino {
                text,
                reverse,
                traditional,
            } => {
                use w2g_desktop::services::sino_vietnamese::{
                    HanMode, han_to_sino_vietnamese, sino_vietnamese_to_han,
                };
                if reverse {
                    Ok(json!(
                        sino_vietnamese_to_han(
                            &text,
                            if traditional {
                                HanMode::Trad
                            } else {
                                HanMode::Simp
                            }
                        )
                        .map_err(|_| provider_unavailable())?
                    ))
                } else {
                    Ok(json!(
                        han_to_sino_vietnamese(&text).map_err(|_| provider_unavailable())?
                    ))
                }
            }
        }
    }
}

fn local_unavailable() -> ToolFailure {
    ToolFailure::new(
        "local_unavailable",
        "Could not read the local database. No remote state was inferred.",
    )
}
fn provider_unavailable() -> ToolFailure {
    ToolFailure::new(
        "provider_unavailable",
        "The provider could not confirm this lookup. No credential or provider response body is included.",
    )
}

fn album_failure(error: AppError) -> ToolFailure {
    match error {
        AppError::InvalidInput(message) => ToolFailure::new("refused", message),
        AppError::Lock(_) => ToolFailure::new(
            "locked",
            "Another operation holds the library lock. Check the state before making a fresh preview.",
        ),
        AppError::Db(_) => ToolFailure::new(
            "database",
            "The album is unavailable or its name, source ownership, or destination no longer agrees. Check the library before making a fresh preview.",
        ),
        _ => ToolFailure::new(
            "unavailable",
            "Could not complete album verification or storage. Inspect the current library before making a fresh preview.",
        ),
    }
}

fn public_research_report(report: &FindUidReport) -> Value {
    fn user(row: &FindUidUserRecord) -> Value {
        // Deliberately an allowlist: anonymous provider data cannot establish a
        // personal follow relationship. "local_album" is a SQLite observation.
        json!({
            "uid": row.uid, "screen_name": row.screen_name, "verification": row.verification,
            "verified_reason": row.verified_reason, "description": row.description,
            "local_album": row.album,
        })
    }
    let uids: Vec<_> = report.uids.iter().map(user).collect();
    let searches: Vec<_> = report
        .searches
        .iter()
        .map(|s| json!({"query": s.query, "users": s.users.iter().map(user).collect::<Vec<_>>()}))
        .collect();
    json!({"session":"public", "uids":uids,"searches":searches})
}

#[cfg(test)]
mod tests {
    use super::*;
    use w2g_weibo::{
        User,
        find_uid::{FindUidOutcome, FindUidSearchEntry, FindUidUidEntry},
    };

    #[test]
    fn zero_uid_is_refused_before_a_provider_or_plan_call_exists() {
        let home = tempfile::tempdir().unwrap();
        let server = Server {
            home: home.path().into(),
            config: home.path().join("config.toml"),
            db: home.path().join("state.sqlite3"),
            options: super::super::McpArgs {
                allow_network: true,
                allow_album_writes: false,
            },
            pending: std::sync::Mutex::new(None),
            slot: std::sync::Arc::new(tokio::sync::Semaphore::new(1)),
        };
        for value in ["0", "000", "1001"] {
            for (name, args) in [
                ("find_uid", json!({"target":{"kind":"uid","uid":value}})),
                ("sync_plan", json!({"scope":{"kind":"uid","uid":value}})),
            ] {
                assert_eq!(
                    server
                        .parse(name, args.as_object().unwrap().clone())
                        .is_ok(),
                    value == "1001",
                    "{name}: {value}"
                );
            }
        }
        assert!(!server.db.exists());
    }

    #[test]
    fn anonymous_lookup_never_claims_the_operators_follow_status() {
        for following in [false, true] {
            let row = User {
                id: "101".into(),
                screen_name: "Fixture".into(),
                following,
                ..Default::default()
            };
            let outcome = FindUidOutcome {
                uid_entries: vec![FindUidUidEntry::Found(row.clone())],
                search_entries: vec![FindUidSearchEntry::Results {
                    query: "Fixture".into(),
                    users: vec![row],
                    total_found: 1,
                }],
                ..Default::default()
            };
            let cli = outcome.to_report(&AlbumUidMap::new());
            assert_eq!(cli.uids[0].following, following);
            let public = public_research_report(&cli);
            assert_eq!(public["session"], "public");
            for user in [&public["uids"][0], &public["searches"][0]["users"][0]] {
                assert_eq!(user["uid"], "101");
                assert!(user.get("following").is_none());
            }
        }
    }
}
