---
name: library-ops
description: Inspect Weibo2GPhotos albums, resolve source UIDs and distinguish local profiles from Google Photos destination bindings.
---

# Identify an album before changing it

Use `weibo2gphotos album list --filter TEXT --limit 20 --json`. Local names,
Han names and source UIDs can all match. Keep UIDs as strings. When the user
asks for a source lookup, `find-uid` contacts Weibo. `sino-vietnamese` sends
the supplied text to the online dictionary. A reading helps identify a name
but does not establish account ownership. Verify the
exact account rather than picking the first name match.

A local album groups source UIDs. Its title is not a Google Photos identity.
Inspect the saved destination separately. With authorization for online reads,
preview `album bind --name NAME --id ID` (no `--apply`) for an exact Google
Photos ID. Never choose a similar title to resolve an ambiguous match.

For an authorized change through MCP, first preview the exact local album,
source UIDs or destination and show the proposed effect. Apply only that
preview after approval. The MCP binding workflow links an existing Google
Photos ID; it does not create remote albums. Refusal, contention or an unknown
write outcome is not a reason to substitute the unrestricted CLI or retry the
write. Inspect current state first.
