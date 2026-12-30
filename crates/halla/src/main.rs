mod accent;
mod demo;
mod engine;
mod login;
mod omarchy;
mod power;
mod rt;
mod selftest;
mod settings;
mod sidebar;
mod ui;

use adw::prelude::*;
use anyhow::{Context, Result, bail};
use halla_core::{Credentials, KeepClient, Note, NoteKind, Store, auth, keyring, sync};
use serde_json::Value;
use std::{collections::BTreeMap, fs, io::Write, os::unix::fs::DirBuilderExt, path::PathBuf, sync::Mutex};

const USAGE: &str = "\
Halla, a native Google Keep client.

  halla                  open the window
  halla demo             open it with made-up notes; nothing is stored or sent
  halla login            sign in to Google in a window
  halla login --paste    sign in with a cookie copied from a browser
  halla logout           forget the sign-in (the downloaded notes stay)
  halla sync             send and fetch changes
  halla list [--all]     list notes (--all includes the archive and trash)
  halla show ID          show one note; the start of an ID is enough
  halla new TITLE [TEXT] create a note and sync it
  halla media ID         download a note's images, drawings and recordings here
  halla selftest         try every kind of edit on notes it creates and removes

  halla raw ID           a note exactly as Google sends it
  halla fields           names and counts of all fields Google sends, without their contents";

fn main() -> Result<()> {
    tracing_subscriber::fmt().with_writer(std::io::stderr)
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "halla=info,halla_core=info".into())).init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args[..] {
        ["login"] => login::run(),
        ["login", "--paste"] => rt::block_on(login_paste()),
        ["logout"] => { rt::block_on(keyring::clear())?; println!("Signed out."); Ok(()) }
        ["sync"] => rt::block_on(sync_now(&open()?)),
        ["list"] => list(false),
        ["list", "--all"] => list(true),
        ["show", id] => { let s = store()?; print!("{}", render(&find(&s, id)?)); Ok(()) }
        ["new", title] => new(title, ""),
        ["new", title, text] => new(title, text),
        ["media", id] => { let s = open()?; rt::block_on(media(s, id)) }
        ["selftest"] => rt::block_on(async { selftest::run(credentials().await?).await }),
        ["raw", id] => {
            let s = store()?;
            println!("{}", serde_json::to_string_pretty(&s.raw(&find(&s, id)?.id)?)?);
            Ok(())
        }
        ["fields"] => fields(),
        [] => window(false),
        ["demo"] => window(true),
        ["help" | "--help" | "-h"] => { println!("{USAGE}"); Ok(()) }
        _ => bail!("unknown command\n\n{USAGE}"),
    }
}

fn window(demo: bool) -> Result<()> {
    // Its own ID, so the demo never raises the real window or the other way round.
    let app = adw::Application::builder().application_id(if demo { "dev.turbinebmw.Halla.Demo" } else { "dev.turbinebmw.Halla" }).build();
    app.connect_startup(|app| {
        if let Some(display) = gtk4::gdk::Display::default() {
            accent::install_fallback(&display);
            sidebar::install(&display);
            omarchy::install(&display);
        }
        power::watch(|on| {
            engine::SAVE_POWER.store(on, std::sync::atomic::Ordering::Relaxed);
            sidebar::set_power_saver(on);
        });
        let weak = app.downgrade();
        // Closing the window lets an open note save itself first.
        ui::action(app, "quit", &["<Control>q"], move || if let Some(a) = weak.upgrade() { for w in a.windows() { w.close(); } });
    });
    app.connect_activate(move |app| match app.active_window() { Some(w) => w.present(), None => ui::build(app, demo) });
    app.run_with_args::<&str>(&[]);
    Ok(())
}

async fn credentials() -> Result<Credentials> {
    keyring::load().await?.context("not signed in; run `halla login`")
}

struct Session { credentials: Credentials, store: Mutex<Store> }

fn open() -> Result<Session> {
    let credentials = rt::block_on(credentials())?;
    let store = Mutex::new(open_store(&credentials.email)?);
    Ok(Session { credentials, store })
}

/// One database per account, so signing in to another never mixes their notes.
fn open_store(email: &str) -> Result<Store> {
    let dirs = directories::ProjectDirs::from("dev", "turbinebmw", "halla").context("no home directory")?;
    let dir = dirs.data_dir().join(email.to_lowercase().replace('/', "_"));
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    Ok(Store::open(&dir.join("keep.db"))?)
}

fn store() -> Result<Store> { Ok(open()?.store.into_inner().unwrap()) }

async fn sync_now(s: &Session) -> Result<()> {
    let r = sync(&KeepClient::new(s.credentials.clone())?, &s.store).await?;
    let store = s.store.lock().unwrap();
    println!("Synced: {} received, {} sent. {} notes here.", r.received, r.sent, store.notes()?.len());
    if r.conflicts > 0 { println!("{} texts were changed in two places; both versions are kept in the database.", r.conflicts); }
    Ok(())
}

fn find(s: &Store, id: &str) -> Result<Note> {
    let mut found = s.notes()?.into_iter().filter(|n| n.id.starts_with(id));
    let note = found.next().with_context(|| format!("no note with ID {id}; see `halla list --all`"))?;
    if note.id != id && found.next().is_some() { bail!("several notes start with {id}; give more of the ID"); }
    Ok(note)
}

fn list(all: bool) -> Result<()> {
    let mut notes = store()?.notes()?;
    notes.retain(|n| all || !(n.archived || n.trashed));
    notes.sort_by_key(|n| !n.pinned);
    for n in &notes {
        let state = match n { _ if n.trashed => "trash", _ if n.archived => "archive", _ if n.pinned => "pinned", _ => "" };
        let first = n.text.lines().next().or(n.items.first().map(|i| i.text.as_str())).unwrap_or_default();
        let title = if n.title.is_empty() { first } else { &n.title };
        println!("{}  {state:<7} {:<8} {}{}", n.id, n.color, title.chars().take(60).collect::<String>(), if n.pending { "  (not synced)" } else { "" });
    }
    println!("{} notes", notes.len());
    Ok(())
}

fn render(n: &Note) -> String {
    let mut out = format!("{}\n{}\n", n.title, "─".repeat(n.title.chars().count().max(8)));
    match n.kind {
        NoteKind::Text => out += &format!("{}\n", n.text),
        NoteKind::List => for i in &n.items { out += &format!("{}{} {}\n", if i.parent.is_some() { "    " } else { "" }, if i.checked { "☑" } else { "☐" }, i.text); }
    }
    let names: Vec<_> = n.labels.iter().map(|l| l.name.as_str()).collect();
    if !names.is_empty() { out += &format!("\nLabels: {}\n", names.join(", ")); }
    if !n.collaborators.is_empty() { out += &format!("Shared: {}\n", n.collaborators.join(", ")); }
    for m in &n.media { out += &format!("Attachment: {} ({})\n", m.kind.to_lowercase(), m.mime); }
    out
}

fn new(title: &str, text: &str) -> Result<()> {
    let s = open()?;
    let id = s.store.lock().unwrap().create_note(title, text)?;
    println!("Created {id}");
    rt::block_on(sync_now(&s))
}

async fn media(s: Session, id: &str) -> Result<()> {
    let note = find(&s.store.lock().unwrap(), id)?;
    if note.media.is_empty() { bail!("this note has no attachments"); }
    let client = KeepClient::new(s.credentials)?;
    let parent = note.server_id.as_deref().context("this note hasn't been synced yet")?;
    for (i, m) in note.media.iter().enumerate() {
        let Some(blob) = &m.server_id else { continue };
        let (bytes, mime) = client.media(parent, blob, m.drawing_id.as_deref()).await?;
        let mime = mime.unwrap_or_else(|| m.mime.clone());
        // Only a plain word from the server ends up in the file name.
        let ext: String = mime.split(';').next().unwrap_or_default().rsplit('/').next().unwrap_or_default().chars().filter(char::is_ascii_alphanumeric).take(8).collect();
        let path = PathBuf::from(format!("halla-{}-{}.{}", note.id.split('.').next().unwrap_or("note"), i + 1, if ext.is_empty() { "bin" } else { &ext }));
        fs::OpenOptions::new().write(true).create_new(true).open(&path).with_context(|| format!("creating {}", path.display()))?.write_all(&bytes)?;
        println!("{} ({mime}, {} bytes)", path.display(), bytes.len());
    }
    Ok(())
}

fn fields() -> Result<()> {
    fn walk(path: String, v: &Value, counts: &mut BTreeMap<String, usize>) {
        match v {
            Value::Object(o) => for (k, v) in o {
                let path = format!("{path}.{k}");
                *counts.entry(path.clone()).or_default() += 1;
                walk(path, v, counts);
            },
            Value::Array(a) => for v in a { walk(format!("{path}[]"), v, counts); },
            _ => {}
        }
    }
    let mut counts = BTreeMap::new();
    for n in store()?.server_nodes()? { walk(n["type"].as_str().unwrap_or("?").into(), &n, &mut counts); }
    for (path, n) in counts { println!("{n:>6}  {path}"); }
    Ok(())
}

async fn login_paste() -> Result<()> {
    println!("1. In a private browser window, sign in at {}", auth::SIGN_IN_URL);
    println!("2. Press \"I agree\". The page then loads forever; that's expected.");
    println!("3. In the developer tools, copy the `{}` cookie of accounts.google.com.\n", auth::SIGN_IN_COOKIE);
    let ask = |what: &str| -> Result<String> {
        print!("{what}: ");
        std::io::stdout().flush()?;
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        Ok(line.trim().to_owned())
    };
    let email = ask("Google account")?;
    let cookie = ask("Cookie value")?;
    let c = auth::exchange(auth::AUTH_URL, &email, &cookie).await?;
    keyring::save(&c).await?;
    println!("Signed in as {}. The sign-in is stored in your system keyring.", c.email);
    Ok(())
}
