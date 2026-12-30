# Halla

A native GTK4/libadwaita client for **Google Keep** on Linux, written in Rust. *Hålla* is
Swedish for "to keep" or "to hold".

Keep has no public API for personal accounts, so Halla speaks the sync protocol of Keep's
Android app. That protocol is undocumented and Google can change it at any time. Notes are
stored locally, so they stay readable and editable even when syncing breaks.

**Status:** notes, lists, colours, labels, formatting, pinning, archive, trash and search work,
online and offline. Not there yet: adding images, changing who a note is shared with, and
turning a note into a list or back. Reminders are out of scope.

## Trying it

```sh
cargo run                # the app; the first start asks you to sign in on Google's own page
cargo run -- demo        # the app with made-up notes; nothing is stored or sent
cargo run -- selftest    # try every kind of edit on notes it creates and removes
cargo run -- help        # everything else
```

`./install.sh` adds Halla to the app launcher, for your user only; `./uninstall.sh` removes it.

The sign-in gives Halla a token that opens much more of the Google account than Keep. It is
stored only in the system keyring. To revoke the
token, remove the Android device under *Your devices* in the Google account's security settings.

## Layout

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

## Keys

**Ctrl+N** new note, **Ctrl+Shift+N** new list, **Ctrl+F** search, **Ctrl+R** sync now. In a
list, **Enter** splits an item, **Backspace** at the start joins it with the one above, and
**Tab** / **Shift+Tab** move it in and out. Drag the handle to reorder. Right-click a card for
its menu.

In a note: **Ctrl+B**, **Ctrl+I**, **Ctrl+U** for bold, italic and underline, **Ctrl+Alt+1** and
**Ctrl+Alt+2** for headings, **Ctrl+Alt+0** for a normal line, **Ctrl+\\** to clear formatting,
**Ctrl+Z** and **Ctrl+Shift+Z** to undo and redo.

## Appearance

As in Bubo: Halla follows the Omarchy theme, and a theme can ship a `halla.css` for changes.
The sidebar can be made see-through in the preferences.

## Tests

`cargo test` needs no account or display. `cargo test -p halla -- --ignored editing_notes` opens
a window and tries the editor.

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

## Licence

MIT. The protocol was learned from [gkeepapi](https://github.com/kiwiz/gkeepapi),
[gpsoauth](https://github.com/simon-weber/gpsoauth) and
[gkeep](https://github.com/robert-crandall/gkeep), all MIT. The recorded answers in
`crates/halla-core/tests/data/` come from gkeepapi.
