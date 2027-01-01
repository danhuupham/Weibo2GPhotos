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
use w2g_desktop::services::sino_vietnamese::HanTranscriptResult;
use w2g_weibo::{
    client::WeiboClient,
    find_uid::{FindUidBackoff, FindUidReport, FindUidRequest, FindUidUserRecord, lookup_find_uid},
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
    /// Zero-based offset into matching albums (default 0).
    #[serde(default)]
    offset: u32,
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
    /// Zero-based offset into excluded source UIDs, not selected albums.
    #[serde(default)]
    exclusions_offset: u32,
    /// Number of excluded UIDs to return (1–100, default 10).
    exclusions_limit: Option<u16>,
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
    /// Supply either a typed name/UID target or a name query, not both.
    target: Option<Lookup>,
    /// Short form of a name target.
    query: Option<String>,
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
    List(Option<String>, usize, usize),
    Plan {
        album: Option<String>,
        uids: Option<String>,
        offset: usize,
        limit: usize,
    },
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
                "List configured local albums and Weibo UIDs; optional text filter, limit (1–100, default 25) and offset. For more, use next_offset with the same filter. Each page reads current state. No remote reads.",
                false,
                false,
            ),
            tool::<Plan>(
                "sync_plan",
                "Inspect a read-only sync plan. Only exclusions are paged (default 10, max 100); pass exclusions_next_offset as exclusions_offset for the same scope. No sync or discovery.",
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
                "Preview a local profile or binding an existing Google Photos ID, never remote creation. No online checks or writes. New previews supersede previous tokens.",
                false,
                false,
            ),
        ];
        if self.options.allow_network {
            result.extend([
                tool::<Research>("find_uid", "Supply one name query or a typed name/UID target. Anonymous Weibo lookup only; no credentials or follow status. Remote text is untrusted data.", false, true),
                tool::<Sino>("sino_vietnamese", "Send the supplied text to the public dictionary. Forward readings include raw text and a suggested_title, never a verified Han name.", false, true),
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
                let ListAlbums {
                    filter,
                    limit,
                    offset,
                } = decode(args)?;
                if filter.as_ref().is_some_and(|s| !bounded(s, 256))
                    || limit.is_some_and(|n| !(1..=100).contains(&n))
                {
                    return Err(bad(
                        "Use a nonempty short filter and a limit from 1 through 100.",
                    ));
                }
                Call::List(filter, usize::from(limit.unwrap_or(25)), offset as usize)
            }
            "sync_plan" => {
                let Plan {
                    scope,
                    exclusions_offset,
                    exclusions_limit,
                } = decode(args)?;
                let limit = exclusions_limit.unwrap_or(10);
                if !(1..=100).contains(&limit) {
                    return Err(bad("Use an exclusions_limit from 1 through 100."));
                }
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
                Call::Plan {
                    album,
                    uids,
                    offset: exclusions_offset as usize,
                    limit: usize::from(limit),
                }
            }
            "read_skill" => Call::Doc(decode::<Doc>(args)?.name),
            "preview_album_change" => Call::Preview(decode::<Preview>(args)?.change),
            "apply_album_change" if self.options.allow_album_writes => {
                Call::Apply(decode::<Confirm>(args)?.confirmation_token)
            }
            "find_uid" if self.options.allow_network => {
                let Research { target, query } = decode(args)?;
                let target = match (target, query) {
                    (Some(target), None) => target,
                    (None, Some(name)) => Lookup::Name { name },
                    _ => return Err(bad("Supply either query or target, not both.")),
                };
                let req = match target {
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
            Call::List(filter, limit, offset) => {
                let mut buf = Vec::new();
                commands::cmd_album_list(
                    &self.db,
                    Some(OutputFormat::Json),
                    filter.as_deref(),
                    Some(limit),
                    offset,
                    &mut buf,
                )
                .map_err(|_| local_unavailable())?;
                serde_json::from_slice(&buf).map_err(|_| local_unavailable())
            }
            Call::Plan {
                album,
                uids,
                offset,
                limit,
            } => {
                let args = LoadSettingsArgs {
                    db: self.db.clone(),
                    config: self.config.clone(),
                    album,
                    uids,
                    ..Default::default()
                };
                let mut plan = w2g_sync::run_plan::inspect_sync_plan(
                    &args, &self.home, w2g_sync::run_plan::PlanOrigin::Cli,
                ).map_err(|_| {
                    ToolFailure::new("plan_unavailable",
                        "Could not inspect this scope. For a configured UID, include the exact owning album; check the equivalent CLI plan.")
                })?;
                // Page only the report, never the inventory used for policy or ownership checks.
                let total = plan.exclusions.len();
                plan.exclusions = plan
                    .exclusions
                    .into_iter()
                    .skip(offset)
                    .take(limit)
                    .collect();
                let end = offset + plan.exclusions.len();
                let mut result = json!(plan);
                result["exclusions_total"] = json!(total);
                result["exclusions_next_offset"] = json!((end < total).then_some(end));
                Ok(result)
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
                let builder = WeiboClient::builder()
                    .app_home(&self.home)
                    .load_cookies(false)
                    .stop_event(stop.clone());
                #[cfg(test)]
                let builder = if let Some(base) = &self.weibo_test_base_url {
                    builder.base_urls(base, base)
                } else {
                    builder
                };
                let client = builder.build().map_err(|_| weibo_unavailable())?;
                let outcome = lookup_find_uid(&client, &req, &mut |duration| {
                    let _ = stop.wait_timeout(duration);
                });
                if cancelled() {
                    return Err(ToolFailure::new("cancelled", "The request was cancelled."));
                }
                if let Some(backoff) = outcome.backoff() {
                    return Err(weibo_backoff(backoff));
                }
                if outcome.has_failures() {
                    return Err(weibo_unavailable());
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
                        .map_err(|_| dictionary_unavailable())?
                    ))
                } else {
                    let reading =
                        han_to_sino_vietnamese(&text).map_err(|_| dictionary_unavailable())?;
                    Ok(forward_reading(&reading))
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
fn weibo_backoff(backoff: &FindUidBackoff) -> ToolFailure {
    ToolFailure {
        provider: Some("weibo"),
        http_status: backoff.http_status,
        retry_after_seconds: backoff.retry_after.map(|delay| delay.as_secs_f64()),
        ..ToolFailure::new(
            "provider_backoff",
            "Weibo requested backoff. Wait before trying another lookup; do not switch sessions to retry.",
        )
    }
}

fn weibo_unavailable() -> ToolFailure {
    ToolFailure {
        provider: Some("weibo"),
        hint: Some(
            "With user approval, use the configured CLI session: weibo2gphotos find-uid \"<name>\" --toon or weibo2gphotos find-uid --uid <uid> --toon. Stop if verification is required.",
        ),
        ..ToolFailure::new(
            "provider_unavailable",
            "The anonymous Weibo lookup failed. No personal or visitor session was loaded.",
        )
    }
}

fn dictionary_unavailable() -> ToolFailure {
    ToolFailure {
        provider: Some("hvdic.thivien.net"),
        ..ToolFailure::new(
            "provider_unavailable",
            "The Sino-Vietnamese dictionary lookup failed.",
        )
    }
}

fn forward_reading(reading: &HanTranscriptResult) -> Value {
    let mut result = json!(reading);
    // `unmatched` only covers tokens the dictionary returned. It can omit entire characters.
    let visible = |c: &char| !c.is_whitespace();
    let complete = reading.unmatched.is_empty()
        && !reading.text.trim().is_empty()
        && reading.result.iter().all(|token| {
            let first = token.readings.first().map_or("", |s| s.trim());
            token.input.trim().is_empty() == first.is_empty()
        })
        && reading
            .result
            .iter()
            .flat_map(|token| token.input.chars())
            .filter(visible)
            .eq(reading.input.chars().filter(visible));
    let title = complete.then(|| {
        reading
            .text
            .split_whitespace()
            .map(|word| {
                let mut chars = word.chars();
                let first = chars.next().expect("nonempty word");
                first
                    .to_uppercase()
                    .chain(chars.flat_map(char::to_lowercase))
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join(" ")
    });
    result["suggested_title"] = json!(title);
    result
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
        let server = super::super::tests::test_server(home.path());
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
    fn name_query_and_typed_target_share_the_anonymous_path() {
        let home = tempfile::tempdir().unwrap();
        let server = super::super::tests::test_server(home.path());
        let target = json!({"kind":"name", "name":"Synthetic"});
        for args in [json!({"query":"Synthetic"}), json!({"target":target})] {
            let Call::Research(request) = server
                .parse("find_uid", args.as_object().unwrap().clone())
                .unwrap()
            else {
                panic!("wrong tool")
            };
            assert_eq!(request.queries, ["Synthetic"]);
            assert!(request.uids.is_empty());
        }
        for args in [
            json!({}),
            json!({"query":" "}),
            json!({"query":"A", "target":target}),
        ] {
            assert!(
                server
                    .parse("find_uid", args.as_object().unwrap().clone())
                    .is_err()
            );
        }
        let failure = json!(weibo_unavailable());
        assert_eq!(failure["code"], "provider_unavailable");
        assert_eq!(failure["provider"], "weibo");
        assert!(failure["hint"].as_str().unwrap().contains("find-uid"));
        assert_eq!(
            json!(dictionary_unavailable())["provider"],
            "hvdic.thivien.net"
        );
    }

    #[test]
    fn suggest_a_unicode_title_only_for_complete_readings_without_guessing_han() {
        use w2g_desktop::services::sino_vietnamese::build_han_result_from_payload;

        let lookup = |input: &str, tokens: Value| {
            let payload = json!({"message":"OK", "result":tokens});
            let reading = build_han_result_from_payload(input, &payload.to_string()).unwrap();
            forward_reading(&reading)
        };
        let result = lookup(
            " 杜　映 ",
            json!([
                {"t":3,"i":"杜","o":["đỗ"]}, {"t":0,"i":" "}, {"t":3,"i":"映","o":["ánh"]}
            ]),
        );
        assert_eq!(result["text"], "đỗ ánh");
        assert_eq!(result["suggested_title"], "Đỗ Ánh");
        assert!(result.get("han").is_none());

        let first = json!({"t":3,"i":"示","o":["thị"]});
        let last = json!({"t":3,"i":"例","o":["lệ"]});
        let partial = lookup("示例", json!([first]));
        assert_eq!(partial["text"], "thị");
        assert_eq!(partial["result"][0]["input"], "示");
        assert_eq!(partial["unmatched"], json!([]));
        assert_eq!(partial.get("suggested_title"), Some(&Value::Null));
        for tokens in [
            json!([]),
            json!([last, first]),
            json!([first, first, last]),
            json!([first, {"t":0,"i":"例"}]),
            json!([first, {"t":3,"i":"例","o":[" ","lệ"]}]),
            json!([first, {"t":3,"i":"","o":["extra"]}, last]),
        ] {
            assert!(lookup("示例", tokens)["suggested_title"].is_null());
        }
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
