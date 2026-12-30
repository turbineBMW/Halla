<img src="data/icons/halla-128.png" alt="" width="96">

# Halla

A native Google Keep client for Linux, built with Rust, GTK 4 and libadwaita. *Hålla* is Swedish
for "to keep" or "to hold".

- Notes, lists, colours, labels, headings and bold, italic and underlined text
- Pin, archive, trash and search
- Works offline, and picks up changes from your phone within seconds
- Follows the Omarchy theme, with an optional see-through sidebar

Not there yet: adding images, changing who a note is shared with, and turning a note into a list
or back. Reminders are left out on purpose.

> Halla is unofficial and not connected to Google. Keep has no public API for personal accounts,
> so Halla speaks the undocumented protocol of Keep's Android app, which Google can change at any
> time. Your notes are also stored on your computer, so you can still read them if that happens.

## Install

You need Rust. On Arch and Omarchy the script installs the other packages; elsewhere it lists them.

```sh
git clone https://github.com/turbineBMW/Halla.git
cd Halla
./install.sh
```

This installs Halla for your user only; `./uninstall.sh` removes it. To look around without an
account, run `halla demo`. `halla help` lists the terminal commands.

## Your sign-in

You sign in on Google's own page. The token Halla gets opens much more of your account than Keep,
so it is stored only in the system keyring. To revoke it, remove the Android device under *Your
devices* in your Google account's security settings.

## Keys

| | |
|---|---|
| Ctrl+N, Ctrl+Shift+N | New note, new list |
| Ctrl+F | Search |
| Ctrl+R | Sync now |
| Ctrl+B, Ctrl+I, Ctrl+U | Bold, italic, underline |
| Ctrl+Alt+1, 2, 0 | Heading 1, heading 2, normal text |
| Ctrl+\\ | Clear formatting |
| Tab, Shift+Tab | Move a list item in or out |

## Development

`cargo test` needs no account or display. [How Halla works](docs/internals.md) covers the code,
how edits are stored, and what is known about the protocol.

## Licence

[MIT](LICENSE). The protocol was learned from [gkeepapi](https://github.com/kiwiz/gkeepapi),
[gpsoauth](https://github.com/simon-weber/gpsoauth) and
[gkeep](https://github.com/robert-crandall/gkeep), all MIT. The recorded answers in
`crates/halla-core/tests/data/` come from gkeepapi.
