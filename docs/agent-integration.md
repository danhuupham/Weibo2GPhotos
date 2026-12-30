# Use an AI assistant with the installed app

The assistant runs in your own MCP client, not inside Studio. These commands
were added after the v0.1.0 release. If `weibo2gphotos mcp --help` is available
in your build, the installed executable can serve local tools over standard
input and output. You do not need a source checkout, Rust, a second server
executable, an API key for Weibo2GPhotos, or a network listener. Your chosen AI client
may have its own account or model requirements.

## Connect a local client

In VS Code, open the user MCP configuration (the editor-managed `mcp.json`)
and add the following entry under `servers`. Replace the example paths with
the installed executable and the app home you intend to inspect. On Linux,
use absolute Linux paths instead. The server process must run on the computer
that owns that app home.

```json
{
  "servers": {
    "weibo2gphotos": {
      "type": "stdio",
      "command": "C:\\Tools\\weibo2gphotos.exe",
      "args": ["--home", "C:\\Libraries\\Example", "mcp"]
    }
  }
}
```

Start the server from the client, inspect its discovered tools, then ask it to
list the local albums or show a sync plan for one album. No separate terminal
server is needed. Tool results can contain library data: use only clients you
trust with that data. Keep private workflow notes in your own agent setup,
not in this configuration or an exported skill.

By default the server is offline and read-only. The client can also read the
guide and the three skills as versioned MCP resources. Start with these
defaults; pass options after `mcp` only when needed:

- `--allow-network`: permit online account research and dictionary lookup.
  Search terms go to Weibo; Sino–Vietnamese text goes to the third-party
  dictionary. These are not local searches. Public Weibo results do not report
  whether your personal account follows someone.
- `--allow-album-writes`: permit scoped local album changes. Linking an exact
  existing Google Photos ID also needs network access to verify its readability.
  These options do not grant remote album creation or permission to sync.

Show the exact preview before approving a change; a local binding is not
proof of remote write access. Disconnecting the client does not roll back a
write that has already started.

For configuration details, see the
[VS Code MCP configuration reference](https://code.visualstudio.com/docs/agents/reference/mcp-configuration).
Other local stdio clients can launch the same command with the same argument
array, but their configuration file formats differ.

For a single UID that already belongs to an album, include both values in
`sync_plan`: `{"scope":{"kind":"uid","uid":"1002","album":"Aster Vale"}}`.
This retains the same ownership guard as CLI `sync --plan --album … --uids …`.

## Install or read the public skills

Run the installed binary (use its full path if it is not on `PATH`):

```text
weibo2gphotos skills list --json
weibo2gphotos skills show library-ops
weibo2gphotos skills export w2g-agent-bundle
```

Export writes into a **new** directory. Inside `w2g-agent-bundle/skills/`,
each named directory contains its own `SKILL.md`. Point your agent at that
skills directory, or copy the three named directories into your client's
skills location. If your client does not load skills, read them with
`skills show` instead. The included `VERSION` identifies the binary version;
after an upgrade, export to a fresh directory. Export never installs into a
client automatically or replaces existing files.

Only authentication/verification, library operations and sync operations are
included. The guides are public, compiled into the executable, and contain no
credentials, personal workflows, development skills or library contents.

## Without MCP

Use normal terminal commands. For example, `weibo2gphotos album list --json`
is structured output for scripts; `--toon` is the compact alternative for
agents. `weibo2gphotos sync --plan --album "Aster Vale" --json` inspects scope
without contacting providers. In contrast, `sync --dry-run` can discover posts
and update local state. Neither skills nor an MCP configuration are required
to use the CLI or Studio.
