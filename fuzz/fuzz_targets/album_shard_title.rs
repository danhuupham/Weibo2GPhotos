#![no_main]

use libfuzzer_sys::fuzz_target;
use w2g_core::datetime::{format_album_shard_title, parse_album_shard_title};

fuzz_target!(|input: &[u8]| {
    let [first, second, label @ ..] = input else {
        return;
    };
    let label = String::from_utf8_lossy(label);
    let parent = label.trim();
    if parent.is_empty() {
        return;
    }

    // Real years cover single-year, reversed and increasing ranges.
    let start = 1970 + i32::from(*first);
    let end = 1970 + i32::from(*second);
    let title = format_album_shard_title(&label, start, end);
    assert_eq!(
        parse_album_shard_title(&title),
        Some((parent, (start, end.max(start))))
    );

    // Titles that have been edited aren't canonical shard identifiers.
    assert_eq!(parse_album_shard_title(&format!("{title} ")), None);
});
