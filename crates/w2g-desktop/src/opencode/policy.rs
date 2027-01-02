//! The mode is unique to this *process*: if an incompatible OpenCode ignores the
//! overlay, Studio never submits a prompt to the default autonomous build agent.
use serde_json::{Value, json};

pub(super) fn settings(mode: &str) -> Value {
    let mut permissions = vec![json!({"action":"*","resource":"*","effect":"deny"})];
    // Code Mode may attribute a nested operation to its opaque outer script.
    // Only direct calls with visible arguments can be authorized.
    for action in ["read", "glob", "grep", "external_directory", "shell"] {
        permissions.push(json!({"action":action,"resource":"*","effect":"ask"}));
    }
    let policies: Vec<_> = [
        "experimental.tool.auto",
        "experimental.permission.save",
        "experimental.server.pair",
        "mcp.use",
        "plugin.use",
        "skill.use",
    ]
    .map(|action| json!({"action":action,"resource":"*","effect":"deny"}))
    .into();
    json!({
        "default_agent": mode,
        "agents": {
            (mode): {"description":"Weibo2GPhotos assistant","mode":"primary","permissions": permissions},
            // Private instructions must not be sent to an implicit title model.
            "title": {"disabled": true},
            "summary": {"disabled": true}
        },
        "experimental": {"full_codemode": false, "codemode_agents": false},
        "compaction": {"auto": false, "background": false},
        "policies": policies,
    })
}
