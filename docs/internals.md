# How Halla works

## Where things are

- `crates/halla-core/` — no interface code
  - `auth.rs`     — sign-in cookie → master token → access tokens
  - `client.rs`   — HTTP, behind the `Remote` trait
  - `sync.rs`     — download, then upload; full download when the server asks for one
  - `store.rs`    — SQLite, edits and conflicts
  - `format.rs`   — headings, bold, italic and underline
  - `wire.rs`     — helpers for the raw JSON
  - `model.rs`    — the read-only `Note` the interface shows
- `crates/halla/src/` — the app
  - `engine.rs`   — syncs in the background: after edits, every 2 to 3 seconds while the window
    can be seen, and every 15 while it is hidden
  - `ui/`         — the window: `notes` (sections and grid), `card`, `masonry`, `editor`, `rich`
    (formatted text), `labels`, `prefs`
  - `login.rs`    — Google's sign-in page in a WebView
  - `omarchy/`, `sidebar.rs`, `accent.rs`, `power.rs` — the look, shared with Bubo
  - `demo.rs`, `selftest.rs`

## How edits are stored

Each node (note, list item, attachment) is kept exactly as Google sent it. Local edits are a
separate patch holding only the changed fields. An upload is the patch laid over Google's copy.
So fields Halla doesn't understand are sent back unchanged, and a change made on another device
isn't undone by editing something else here. When a text changed in both places, the local one
wins and both versions go into the `conflicts` table.

Formatting has a table of its own, `formats`: the document as Google has it, and the formatting
wanted here. Only the difference is sent. When both sides changed formatting, the changes are
combined. If Google refuses formatting, text keeps syncing.

## What is known about the protocol

- `POST https://www.googleapis.com/notes/v1/changes` both uploads and downloads. `toVersion` in
  the answer is `targetVersion` in the next request; `truncated` means more pages follow.
- A note is a node under `root`. Its text is a `LIST_ITEM` child, just like the items of a list.
- A node without `parentId` has been deleted. A time in 1970 means "not set".
- Items are ordered by `sortValue`, highest first.
- Keep ignores a check on an item while one indented under it is unchecked.
- About 150 syncs a minute are allowed.
- Formatting: with the capability `CL` and `modelOptions.note.supportedFeatures` = `AAAAAQ==`,
  notes come without text nodes and with `serverChanges` instead: a `snapshot` with a revision, or
  the `changes` since. Both are Google Docs commands. The versions of these answers are separate
  from the others.
  - Positions count UTF-16 units from 1, both ends included. `is` inserts, `ds` deletes, `as`
    styles. `ts_bd`, `ts_it` and `ts_un` are bold, italic and underline, ignored while the same
    name with `_i` is true. `ps_hd` is a heading's level, set on the line break after it, or one
    past the end for the last line.
  - Formatting is sent as `clientChanges`, based on a `clientRevision` that may be out of date.
    A position out of range gives error 400.
  - Text sent the plain way is merged into the document: new characters look like the one before
    them, a new line break ends a normal paragraph.
- Push: Keep's website is told about changes over
  `signaler-pa.googleapis.com/punctual/multi-watch/channel`, on a private topic named `keep`. It
  takes the scope `client_channel`, which Google refuses to the Android app's identity
  (`RESTRICTED_CLIENT`), so Halla polls instead. An empty poll is about 570 bytes.

Not known yet: how images are uploaded.
