//! Syncing in the background. The interface edits the local store and calls `kick`; a task on
//! tokio does the rest and reports back through `events`.
use halla_core::{Error, KeepClient, Media, Note, Result, Store, client::Remote, sync};
use std::{path::PathBuf, sync::{Arc, Mutex, MutexGuard, atomic::{AtomicBool, Ordering}}, time::Duration};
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
            if let Some(p) = &cached {
                let _ = tokio::fs::create_dir_all(p.parent().expect("has a parent")).await;
                if let Err(e) = tokio::fs::write(p, &bytes).await { tracing::warn!("caching an attachment: {e}"); }
            }
            Ok(bytes)
        })
    }
}

impl Drop for Engine {
    fn drop(&mut self) { self.task.abort(); }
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
