//! The limits table in `docs/reference/gphotos-rpc.md` is a deliberately
//! maintained surface; keep its documented defaults equal to the constants.

use std::fs;
use std::path::Path;

use w2g_gphotos::rpc::client::{ALBUM_BATCH_SIZE, ALBUM_ITEM_LIMIT, COMMIT_BATCH_SIZE};
use w2g_gphotos::rpc::gate::{PRIORITY_DRAIN_WAIT_SECS, PRIORITY_MUTATION_WAIT_SECS};
use w2g_gphotos::rpc::transport::{RETRIES, RETRY_AFTER_MAX_SECS};
use w2g_gphotos::search::{
    DEEPEN_MAX_EXTRA_PAGES, SEARCH_KEYWORD_GAP_SEC, SEARCH_PAGE_GAP_SEC, SEARCH_RPC_LIMIT,
    SEARCH_RPC_WINDOW_SEC,
};

fn documented_value(markdown: &str, name: &str) -> Option<f64> {
    let prefix = format!("| `{name}` |");
    let line = markdown.lines().find(|line| line.starts_with(&prefix))?;
    let cell = line.split('|').nth(2)?;
    cell.trim()
        .trim_matches('`')
        .replace('_', "")
        .parse::<f64>()
        .ok()
}

#[test]
fn rpc_limits_table_matches_constants() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/reference/gphotos-rpc.md");
    let markdown = fs::read_to_string(&path).expect("rpc reference must be readable");
    let cases: [(&str, f64); 12] = [
        ("SEARCH_RPC_LIMIT", SEARCH_RPC_LIMIT as f64),
        ("SEARCH_RPC_WINDOW_SEC", SEARCH_RPC_WINDOW_SEC),
        ("SEARCH_KEYWORD_GAP_SEC", SEARCH_KEYWORD_GAP_SEC),
        ("SEARCH_PAGE_GAP_SEC", SEARCH_PAGE_GAP_SEC),
        ("DEEPEN_MAX_EXTRA_PAGES", DEEPEN_MAX_EXTRA_PAGES as f64),
        ("RETRIES", RETRIES as f64),
        ("RETRY_AFTER_MAX_SECS", RETRY_AFTER_MAX_SECS),
        ("COMMIT_BATCH_SIZE", COMMIT_BATCH_SIZE as f64),
        ("ALBUM_BATCH_SIZE", ALBUM_BATCH_SIZE as f64),
        ("ALBUM_ITEM_LIMIT", ALBUM_ITEM_LIMIT as f64),
        ("PRIORITY_DRAIN_WAIT_SECS", PRIORITY_DRAIN_WAIT_SECS),
        ("PRIORITY_MUTATION_WAIT_SECS", PRIORITY_MUTATION_WAIT_SECS),
    ];
    for (name, expected) in cases {
        let actual = documented_value(&markdown, name)
            .unwrap_or_else(|| panic!("limits table row missing or unparsable for {name}"));
        assert!(
            (actual - expected).abs() < f64::EPSILON,
            "{name}: documented {actual} != constant {expected}"
        );
    }
}
