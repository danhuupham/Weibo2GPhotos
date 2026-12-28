use std::fs;
use std::path::Path;

use super::{CheckIssue, extract_heading_slugs, github_heading_slug, process_link_target, run};
use crate::test_support::temp_dir;

#[test]
fn heading_slugs_match_github_rules_and_duplicates() {
    assert_eq!(
        github_heading_slug("Find the code and tests"),
        "find-the-code-and-tests"
    );
    assert_eq!(github_heading_slug("Edit & verify"), "edit--verify");
    assert_eq!(
        github_heading_slug("`state.sqlite3` v18"),
        "statesqlite3-v18"
    );
    assert_eq!(github_heading_slug("snake_case_fn"), "snake_case_fn");

    let md = "# Title\n## Setup\n## Setup\n## Setup\n```md\n## Ignored Heading\n```\n";
    let slugs = extract_heading_slugs(md);
    assert!(slugs.contains("title"));
    assert!(slugs.contains("setup"));
    assert!(slugs.contains("setup-1"));
    assert!(slugs.contains("setup-2"));
    assert!(!slugs.contains("ignored-heading"));
}

#[test]
fn validates_links_anchors_ignored_targets_and_backticks() {
    let root = temp_dir("validate");
    fs::create_dir_all(root.join("docs/design")).unwrap();
    fs::create_dir_all(root.join("crates/w2g-core/src")).unwrap();
    fs::create_dir_all(root.join(".agents/skills/demo")).unwrap();
    fs::create_dir_all(root.join(".cargo")).unwrap();

    fs::write(root.join("crates/w2g-core/src/config.rs"), "// ok\n").unwrap();
    fs::write(root.join(".cargo/config.toml"), "# tracked cargo config\n").unwrap();
    fs::write(root.join("config.example.toml"), "# ok\n").unwrap();
    fs::write(root.join("config.toml"), "# secret\n").unwrap();
    fs::write(
        root.join("docs/design/guide.md"),
        "# Guide\n\n[Rules](#rules) · [Rules again](#rules-1)\n\n## Rules\n\n## Rules\n",
    )
    .unwrap();
    fs::write(
        root.join("AGENTS.md"),
        concat!(
            "# Agent\n",
            "- Valid link: [guide](docs/design/guide.md#rules-1)\n",
            "- Valid example: [cfg](config.example.toml)\n",
            "- Tracked nested config: [cargo](.cargo/config.toml)\n",
            "- External: [web](https://example.com/no-check)\n",
            "- Broken anchor: [bad](docs/design/guide.md#nope)\n",
            "- Ignored link: [secret](config.toml)\n",
            "- Missing file: [gone](docs/missing.md)\n",
            "- Valid backtick: `crates/w2g-core/src/config.rs:12-20`\n",
            "- Glob skipped: `crates/*/Cargo.toml`\n",
            "- Placeholder skipped: `crates/<crate>/src/<mod>.rs`\n",
            "- Brace skipped: `crates/w2g-core/src/{a,b}.rs`\n",
            "- Broken backtick: `crates/w2g-core/src/nope.rs`\n",
            "```md\n",
            "[in-fence](docs/also-missing.md) `crates/nope/ignored.rs`\n",
            "```\n",
        ),
    )
    .unwrap();

    let report = run(&root).unwrap();

    assert_eq!(report.files_checked, 2);
    let msgs: Vec<&str> = report.issues.iter().map(|i| i.message.as_str()).collect();
    assert_eq!(msgs.len(), 4, "unexpected issues: {msgs:?}");
    assert!(msgs.iter().any(|m| m.contains("#nope")));
    assert!(
        msgs.iter()
            .any(|m| m.contains("git-ignored path `config.toml`"))
    );
    assert!(
        msgs.iter()
            .any(|m| m.contains("broken link `docs/missing.md`"))
    );
    assert!(
        msgs.iter()
            .any(|m| m.contains("missing backticked path `crates/w2g-core/src/nope.rs`"))
    );
}

#[test]
fn vendored_gpui_kit_skills_are_not_scanned() {
    let root = temp_dir("vendored-skills");
    fs::create_dir_all(root.join(".agents/skills/gpui-kit/references")).unwrap();
    fs::create_dir_all(root.join(".agents/skills/gpui-kit-design-guides")).unwrap();
    fs::create_dir_all(root.join(".agents/skills/demo")).unwrap();

    fs::write(root.join("AGENTS.md"), "# Agent\n").unwrap();
    fs::write(
        root.join(".agents/skills/gpui-kit/SKILL.md"),
        "# Upstream\n\n[gone](../../../examples/missing.rs)\n",
    )
    .unwrap();
    fs::write(
        root.join(".agents/skills/gpui-kit-design-guides/SKILL.md"),
        "# Upstream\n\n[gone](./style)\n",
    )
    .unwrap();
    fs::write(
        root.join(".agents/skills/demo/SKILL.md"),
        "# Demo\n\n[gone](./missing.md)\n",
    )
    .unwrap();

    let report = run(&root).unwrap();

    assert_eq!(report.files_checked, 2);
    assert_eq!(
        report.issues.len(),
        1,
        "unexpected issues: {:?}",
        report.issues
    );
    assert!(
        report.issues[0].file.contains(".agents/skills/demo"),
        "non-vendored skill must still be scanned: {:?}",
        report.issues
    );
}

#[test]
fn checks_relative_source_paths_without_requiring_a_document_outline() {
    let root = temp_dir("source-guard");
    fs::create_dir_all(root.join("docs/design")).unwrap();
    fs::create_dir_all(root.join("crates/w2g-core/src/rpc")).unwrap();
    fs::create_dir_all(root.join("crates/w2g-missing")).unwrap();
    fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
    fs::write(root.join("crates/w2g-core/Cargo.toml"), "[package]\n").unwrap();
    fs::write(root.join("crates/w2g-missing/Cargo.toml"), "[package]\n").unwrap();
    fs::write(root.join("crates/w2g-core/src/rpc/gate.rs"), "// ok\n").unwrap();
    fs::write(
        root.join("docs/design/architecture.md"),
        concat!(
            "# Architecture\n\n",
            "## Topology\n\n",
            "- Manifest: [core](../../crates/w2g-core/Cargo.toml)\n",
            "- Valid relative source path: `rpc/gate.rs`\n",
            "- Stale relative source path: `missing/file.rs`\n",
            "## Migration from schema v1\n",
        ),
    )
    .unwrap();
    fs::write(root.join("docs/design/guide.md"), "## Guide\n").unwrap();
    fs::write(root.join("docs/README.md"), "# Docs\n").unwrap();

    let report = run(&root).unwrap();
    assert_eq!(report.issues.len(), 1, "{:?}", report.issues);
    assert!(
        report.issues[0]
            .message
            .contains("unresolved source path `missing/file.rs`")
    );
}

#[test]
fn link_targets_percent_decode_and_stay_in_root() {
    let root = temp_dir("percent-decode");
    let docs = root.join("docs");
    fs::create_dir_all(docs.join("sub")).unwrap();
    let source_abs = docs.join("sub/page.md");

    let resolve = |parent: &Path, raw: &str| {
        let mut pending = Vec::new();
        let mut issues: Vec<CheckIssue> = Vec::new();
        process_link_target(
            &root,
            parent,
            &source_abs,
            "docs/sub/page.md",
            1,
            raw,
            &mut pending,
            &mut issues,
        );
        (pending, issues)
    };

    // Encoded space and '#', multi-byte UTF-8, invalid escape, invalid UTF-8.
    for (raw, expected) in [
        ("my%20file%23name.md", "docs/sub/my file#name.md"),
        ("%E2%82%AC.md", "docs/sub/€.md"),
        ("%zz.md", "docs/sub/%zz.md"),
        ("%FF.md", "docs/sub/\u{FFFD}.md"),
    ] {
        let (pending, issues) = resolve(&docs.join("sub"), raw);
        assert!(issues.is_empty(), "{raw}: {issues:?}");
        assert_eq!(pending.len(), 1, "{raw}");
        assert_eq!(pending[0].resolved_rel, expected, "{raw}");
    }

    for raw in [r"sub\page.md", "sub%5Cpage.md", r"sub/nested\page.md"] {
        let (pending, issues) = resolve(&docs, raw);
        assert!(pending.is_empty(), "{raw}");
        assert_eq!(issues.len(), 1, "{raw}");
        assert!(issues[0].message.contains("use `/`"), "{raw}");
    }

    // Encoded traversal that escapes the repository root is rejected.
    let (pending, issues) = resolve(&docs.join("sub"), "..%2F..%2F..%2Fsecret.md");
    assert!(pending.is_empty());
    assert_eq!(issues.len(), 1);
    assert!(issues[0].message.contains("escapes repository root"));

    // Windows drive-prefixed segments (leading or embedded) are rejected:
    // PathBuf::push would reinterpret them as a prefix and escape root.
    for raw in ["C%3Aevil.md", "sub%2FC%3A%5Cevil.md"] {
        let (pending, issues) = resolve(&docs.join("sub"), raw);
        assert!(pending.is_empty(), "{raw}: {issues:?}");
        assert_eq!(issues.len(), 1, "{raw}");
        assert!(
            issues[0].message.contains("escapes repository root"),
            "{raw}: {}",
            issues[0].message
        );
    }

    // Encoded control characters never reach path joining (they would
    // corrupt the line-delimited `git check-ignore --stdin` input).
    for raw in ["a%0Ab.md", "a%0Db.md"] {
        let (pending, issues) = resolve(&docs.join("sub"), raw);
        assert!(pending.is_empty(), "{raw}: {issues:?}");
        assert_eq!(issues.len(), 1, "{raw}");
        assert!(
            issues[0].message.contains("control characters"),
            "{raw}: {}",
            issues[0].message
        );
    }
}
