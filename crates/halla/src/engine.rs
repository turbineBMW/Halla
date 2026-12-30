//! Syncing in the background. The interface edits the local store and calls `kick`; a task on
//! tokio does the rest and reports back through `events`.
use halla_core::{Error, KeepClient, Media, Note, Result, Store, client::Remote, sync};
use std::{fs, io::Write, os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt}, path::{Path, PathBuf}, sync::{Arc, Mutex, MutexGuard, atomic::{AtomicBool, AtomicU64, Ordering}}, time::Duration};
use tokio::sync::Notify;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Watching { Active, Visible, Hidden }

impl Watching {
    /// How often to look for changes made elsewhere. Google's push channel is closed to the
    /// identity Halla signs in with, but a look that finds nothing is one request of half a
    /// kilobyte, and Keep allows 150 a minute.
    fn poll(self) -> Duration {
        let seconds = match self { Self::Active => 2, Self::Visible => 3, Self::Hidden => 15 };
        Duration::from_secs(if SAVE_POWER.load(Ordering::Relaxed) { seconds * 4 } else { seconds })
    }
}

/// Look less often while the system is saving power.
pub static SAVE_POWER: AtomicBool = AtomicBool::new(false);

/// Wait for a pause in typing before uploading, but not longer than the second value.
const PAUSE: Duration = Duration::from_millis(1200);
const PAUSE_MAX: Duration = Duration::from_secs(6);

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    Syncing,
    /// Everything is in sync; whether anything here changed.
    Synced { changed: bool },
    /// Another program changed the notes here.
    Changed,
    /// Couldn't sync; edits are kept and tried again.
    Offline(String),
    /// Google no longer accepts the sign-in.
    SignedOut,
}

pub struct Engine {
    store: Arc<Mutex<Store>>,
    client: Option<Arc<KeepClient>>,
    kick: Arc<Notify>,
    watching: tokio::sync::watch::Sender<Watching>,
    pub events: async_channel::Receiver<Event>,
    /// Runs one last sync; type-erased so the interface needn't know the remote.
    last: Box<dyn Fn()>,
    task: tokio::task::JoinHandle<()>,
}

impl Engine {
    /// `client` also fetches attachments; without one (the demo) they show as placeholders.
    pub fn start<R: Remote + Send + 'static>(remote: Arc<R>, client: Option<Arc<KeepClient>>, store: Store) -> Self {
        let store = Arc::new(Mutex::new(store));
        let (tx, events) = async_channel::unbounded();
        let kick = Arc::new(Notify::new());
        // Only one sync at a time.
        let gate = Arc::new(tokio::sync::Mutex::new(()));
        let (watching, watched) = tokio::sync::watch::channel(Watching::Active);
        let task = crate::rt::spawn(run(remote.clone(), store.clone(), kick.clone(), watched, gate.clone(), tx));
        let last = {
            let store = store.clone();
            Box::new(move || {
                let (remote, store, gate) = (remote.clone(), store.clone(), gate.clone());
                let _ = crate::rt::block_on(tokio::time::timeout(Duration::from_secs(4), async move {
                    let _one = gate.lock().await;
                    sync(&*remote, &store).await
                }));
            })
        };
        Self { store, client, kick, watching, events, last, task }
    }

    /// Keep the guard for one statement only: a second lock on this thread would hang.
    pub fn store(&self) -> MutexGuard<'_, Store> { self.store.lock().unwrap_or_else(|e| e.into_inner()) }

    /// Whether these are made-up notes, with no account behind them.
    pub fn is_demo(&self) -> bool { self.client.is_none() }

    /// Look more often while someone is, and right away when they come back.
    pub fn watching(&self, how: Watching) { self.watching.send_if_modified(|w| std::mem::replace(w, how) != how); }

    pub fn kick(&self) { self.kick.notify_one(); }

    /// Upload what is still waiting before the app quits. Whatever doesn't make it in a few
    /// seconds goes out at the next start.
    pub fn finish(&self) {
        let waiting = self.store().pending_count().unwrap_or(0);
        if waiting > 0 { (self.last)(); }
    }

    /// An attachment's contents, from the cache or Google.
    pub fn media(&self, note: &Note, media: &Media) -> Option<impl Future<Output = Result<Vec<u8>>> + Send + 'static> {
        let (client, parent, blob) = (self.client.clone()?, note.server_id.clone()?, media.server_id.clone()?);
        let drawing = media.drawing_id.clone();
        // Drawings change under the same ID, so they aren't cached.
        let cached = if drawing.is_none() { cache_path(&blob) } else { None };
        Some(async move {
            if let Some(p) = &cached && let Ok(bytes) = tokio::fs::read(p).await { return Ok(bytes); }
            let (bytes, _) = client.media(&parent, &blob, drawing.as_deref()).await?;
            let Some(p) = cached else { return Ok(bytes) };
            Ok(tokio::task::spawn_blocking(move || {
                if let Err(e) = keep(&p, &bytes) { tracing::warn!("caching an attachment: {e}"); }
                bytes
            }).await.expect("writing a file doesn't panic"))
        })
    }
}

impl Drop for Engine {
    fn drop(&mut self) { self.task.abort(); }
}

/// Store an attachment where only the user can read it. It gets its name once complete, so a
/// file that is there is whole.
fn keep(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().expect("has a parent");
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    // Earlier versions made it readable for everyone.
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    let part = dir.join(format!("part.{}.{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed)));
    let write = || {
        fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&part)?.write_all(bytes)?;
        fs::rename(&part, path)
    };
    write().inspect_err(|_| { let _ = fs::remove_file(&part); })
}

fn cache_path(blob: &str) -> Option<PathBuf> {
    // Server IDs are letters, digits, `-` and `_`. Anything else doesn't become a file name.
    let safe = !blob.is_empty() && blob.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    Some(directories::ProjectDirs::from("dev", "turbinebmw", "halla").filter(|_| safe)?.cache_dir().join("media").join(blob))
}

async fn run<R: Remote>(remote: Arc<R>, store: Arc<Mutex<Store>>, kick: Arc<Notify>, mut watched: tokio::sync::watch::Receiver<Watching>, gate: Arc<tokio::sync::Mutex<()>>, tx: async_channel::Sender<Event>) {
    loop {
        let _ = tx.send(Event::Syncing).await;
        let result = { let _one = gate.lock().await; sync(&*remote, &store).await };
        let outside = store.lock().unwrap_or_else(|e| e.into_inner()).changed_outside();
        if outside.unwrap_or(false) { let _ = tx.send(Event::Changed).await; }
        let event = match result {
            Ok(r) => Event::Synced { changed: r.received > 0 || r.sent > 0 || r.full },
            Err(Error::Login(e)) => { tracing::warn!("sign-in refused: {e}"); Event::SignedOut }
            Err(e) => { tracing::warn!("sync: {e}"); Event::Offline(e.to_string()) }
        };
        let stop = event == Event::SignedOut;
        let offline = matches!(event, Event::Offline(_));
        if tx.send(event).await.is_err() || stop { return; }
        let last = tokio::time::Instant::now();
        // Without a connection there is no point in asking every few seconds.
        let next = async {
            loop {
                let wait = watched.borrow_and_update().poll().max(Duration::from_secs(if offline { 20 } else { 0 }));
                tokio::select! {
                    () = tokio::time::sleep_until(last + wait) => return,
                    changed = watched.changed() => if changed.is_err() { std::future::pending::<()>().await },
                }
            }
        };
        tokio::select! {
            () = next => {}
            () = kick.notified() => {
                let deadline = tokio::time::Instant::now() + PAUSE_MAX;
                while tokio::time::Instant::now() < deadline && tokio::time::timeout(PAUSE, kick.notified()).await.is_ok() {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use halla_core::fake::Fake;

    #[test]
    fn attachments_are_private_and_never_partial() {
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join("media/blob");
        fs::create_dir(file.parent().unwrap()).unwrap();
        fs::set_permissions(file.parent().unwrap(), fs::Permissions::from_mode(0o755)).unwrap();
        for text in ["one", "two"] {
            keep(&file, text.as_bytes()).unwrap();
            assert_eq!(fs::read(&file).unwrap(), text.as_bytes());
        }
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&file), mode(file.parent().unwrap())), (0o600, 0o700));
        assert_eq!(fs::read_dir(file.parent().unwrap()).unwrap().count(), 1, "nothing else is left");
    }

    #[tokio::test(start_paused = true)]
    async fn notices_what_another_program_wrote() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("keep.db");
        let (tx, events) = async_channel::unbounded();
        let (_watching, watched) = tokio::sync::watch::channel(Watching::Active);
        let remote = Arc::new(Fake::default());
        let task = tokio::spawn(run(remote.clone(), Arc::new(Mutex::new(Store::open(&path).unwrap())), Arc::default(), watched, Arc::default(), tx));
        let look = async || { let mut seen = false; loop { match events.recv().await.unwrap() { Event::Changed => seen = true, Event::Synced { .. } => return seen, _ => {} } } };
        assert!(!look().await && !look().await, "its own writes don't count");
        // The other program also sends the note and takes the news, so a sync finds nothing.
        let other = Mutex::new(Store::open(&path).unwrap());
        other.lock().unwrap().create_note("From a terminal", "").unwrap();
        sync(&*remote, &other).await.unwrap();
        assert!(look().await);
        assert!(!look().await);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn looks_more_often_while_someone_is_watching() {
        let (tx, events) = async_channel::unbounded();
        let (watching, watched) = tokio::sync::watch::channel(Watching::Hidden);
        let task = tokio::spawn(run(Arc::new(Fake::default()), Arc::new(Mutex::new(Store::in_memory().unwrap())), Arc::default(), watched, Arc::default(), tx));
        let synced = async || { while !matches!(events.recv().await.unwrap(), Event::Synced { .. }) {} tokio::time::Instant::now() };
        let start = synced().await;
        let hidden = synced().await;
        assert_eq!((hidden - start).as_secs(), 15);
        // Coming back after longer than the short pause means looking right away.
        tokio::time::sleep(Duration::from_secs(10)).await;
        watching.send(Watching::Active).unwrap();
        let back = synced().await;
        assert_eq!((back - hidden).as_secs(), 10);
        assert_eq!((synced().await - back).as_secs(), 2);
        task.abort();
    }
}
