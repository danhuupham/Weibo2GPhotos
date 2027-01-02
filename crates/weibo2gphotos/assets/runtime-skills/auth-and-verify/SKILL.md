---
name: auth-and-verify
description: Diagnose Weibo2GPhotos credential setup and distinguish on-device configuration from live provider access.
---

# Check account access

Run `weibo2gphotos auth status --json` from the installed distribution.
It reports credential configuration on this device, not whether either provider
currently accepts the credentials or whether an album is writable. A missing
Weibo personal session does not rule out public visitor access.

On Windows, ask the operator to open Studio → Settings → Accounts to connect
Google Photos or sign in to Weibo. On Linux, the operator configures their
authorized credentials through the application's protected credential files.
Never request cookie contents, tokens, or credential files in a conversation,
tool argument or agent instructions. Do not clear or replace credentials
to diagnose a read failure.

When a live check is specifically needed, select the intended provider and
account. For an existing configured album, preview its exact Google Photos
destination using `album bind --name NAME --id ID` **without** `--apply`.
Success verifies that ID at the time of the check, not arbitrary photo
membership or write access. A timeout, throttling or sign-in error leaves
remote state unknown; preserve the local library.

Windows operators can use `auth qr-login` for Weibo, `auth google-login`
for Google Photos, or `auth set` / `auth clear` to manage the protected
store. These are interactive operator tasks, not agent workarounds for a
failed status check. On Linux, the mounted credential backend is read-only.
Use the platform-specific command help; never ask someone to paste a token
into the conversation.
