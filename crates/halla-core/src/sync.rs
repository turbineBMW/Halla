//! One sync: download what changed, then upload local edits. Downloading first keeps the time in
//! which both sides can change the same thing as short as possible.
use crate::{Error, Result, Store, client::{Remote, Upload}, store::{Applied, Pending}};
use serde_json::Value;
use std::sync::Mutex;

/// Nodes per upload; a long list is one node per item.
const BATCH: usize = 200;

#[derive(Default, Debug, PartialEq)]
pub struct Report {
    /// Notes, items and attachments the server sent, including our own edits echoed back.
    pub received: usize,
    pub sent: usize,
    /// Texts changed on both sides; both versions are in the store's `conflicts` table.
    pub conflicts: usize,
    pub full: bool,
}

impl Report {
    fn add(&mut self, a: Applied) { self.received += a.changed; self.conflicts += a.conflicts; }
}

/// Run one sync at a time. The store is only locked between requests, so the interface can keep
/// reading and editing meanwhile.
pub async fn sync(remote: &impl Remote, store: &Mutex<Store>) -> Result<Report> {
    let mut report = notes(remote, store).await?;
    if lock(store).formats_waiting()? {
        match formats(remote, store, &mut report).await {
            Ok(()) => lock(store).formats_checked(true)?,
            // The text is what matters most: it stays in sync even if formatting can't.
            Err(e @ (Error::Api { .. } | Error::Protocol(_))) => {
                tracing::warn!("formatting: {e}");
                lock(store).formats_checked(false)?;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(report)
}

/// Get formatting changes, then send ours. Runs after the notes, so the documents already have
/// the text that our formatting is for.
async fn formats(remote: &impl Remote, store: &Mutex<Store>, report: &mut Report) -> Result<()> {
    pull_formats(remote, store, report).await?;
    // Usually just the note being edited.
    let mut pending = lock(store).pending_formats()?;
    let mut again = true;
    while let Some(sent) = pending.pop() {
        let version = lock(store).format_version()?;
        match remote.changes(Upload { version, nodes: vec![sent.json.clone()], documents: true, ..Default::default() }).await {
            Ok(page) => {
                let followed = !resync_wanted(&page) && lock(store).apply_formats(&page, false)?.is_some();
                lock(store).format_done(&sent)?;
                report.sent += 1;
                if !followed { lock(store).forget_format_version()?; }
                if !followed || truncated(&page) { pull_formats(remote, store, report).await?; }
            }
            // Refused: our copy of the document may be wrong, so try once more with a fresh one.
            Err(Error::Api { code: 400, message }) => {
                tracing::warn!("formatting refused: {message}");
                if again {
                    again = false;
                    lock(store).forget_format_version()?;
                    pull_formats(remote, store, report).await?;
                    pending = lock(store).pending_formats()?;
                } else {
                    lock(store).format_done(&sent)?;
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

async fn pull_formats(remote: &impl Remote, store: &Mutex<Store>, report: &mut Report) -> Result<()> {
    let mut version = lock(store).format_version()?;
    let mut full = version.is_none();
    loop {
        let page = remote.changes(Upload { version: version.clone(), documents: true, ..Default::default() }).await?;
        let applied = if resync_wanted(&page) { None } else { lock(store).apply_formats(&page, full)? };
        let Some(changed) = applied else {
            if full { return Err(Error::Protocol("a full download was refused")); }
            (version, full) = (None, true);
            continue;
        };
        report.received += changed;
        if !truncated(&page) { return Ok(()); }
        let next = lock(store).format_version()?;
        if next == version { return Err(Error::Protocol("more changes promised, but none came")); }
        version = next;
    }
}

/// Everything except formatting.
async fn notes(remote: &impl Remote, store: &Mutex<Store>) -> Result<Report> {
    let mut report = Report::default();
    pull(remote, store, &mut report).await?;
    let pending = lock(store).pending()?;
    let mut labels = pending.labels;
    let mut nodes = pending.nodes;
    while !nodes.is_empty() || !labels.is_empty() {
        let rest = nodes.split_off(nodes.len().min(BATCH));
        let batch = Pending { nodes: std::mem::replace(&mut nodes, rest), labels: std::mem::take(&mut labels) };
        let upload = Upload {
            version: lock(store).version()?,
            nodes: batch.nodes.iter().map(|s| s.json.clone()).collect(),
            labels: batch.labels.iter().map(|s| s.json.clone()).collect(),
            documents: false,
        };
        let page = remote.changes(upload).await?;
        if resync_wanted(&page) {
            // Unclear whether this batch was taken. It stays pending and goes out next time,
            // which is safe because new notes carry their own IDs.
            return full(remote, store, report).await;
        }
        report.add(lock(store).apply(&page, &batch)?);
        report.sent += batch.nodes.len() + batch.labels.len();
        if truncated(&page) { pull(remote, store, &mut report).await?; }
    }
    Ok(report)
}

async fn pull(remote: &impl Remote, store: &Mutex<Store>, report: &mut Report) -> Result<()> {
    loop {
        let version = lock(store).version()?;
        let page = remote.changes(Upload { version: version.clone(), ..Default::default() }).await?;
        if resync_wanted(&page) {
            *report = full(remote, store, std::mem::take(report)).await?;
            return Ok(());
        }
        report.add(lock(store).apply(&page, &Pending::default())?);
        if !truncated(&page) { return Ok(()); }
        if page["toVersion"].as_str() == version.as_deref() { return Err(Error::Protocol("more changes promised, but none came")); }
    }
}

/// The server no longer knows our version: download everything, then swap it in at once.
async fn full(remote: &impl Remote, store: &Mutex<Store>, mut report: Report) -> Result<Report> {
    tracing::info!("Keep asked for a full download");
    let (mut pages, mut version): (Vec<Value>, Option<String>) = (Vec::new(), None);
    loop {
        let page = remote.changes(Upload { version: version.clone(), ..Default::default() }).await?;
        if resync_wanted(&page) { return Err(Error::Protocol("a full download was refused")); }
        let next = page["toVersion"].as_str().map(str::to_owned);
        let more = truncated(&page);
        pages.push(page);
        if !more { break; }
        if next == version { return Err(Error::Protocol("more changes promised, but none came")); }
        version = next;
    }
    report.add(lock(store).replace(&pages)?);
    report.full = true;
    Ok(report)
}

fn lock(store: &Mutex<Store>) -> std::sync::MutexGuard<'_, Store> {
    store.lock().unwrap_or_else(|e| e.into_inner())
}

fn truncated(page: &Value) -> bool { page["truncated"].as_bool().unwrap_or(false) }

fn resync_wanted(page: &Value) -> bool {
    if page["upgradeRecommended"].as_bool() == Some(true) { tracing::warn!("Keep says this client version is out of date"); }
    page["forceFullResync"].as_bool().unwrap_or(false)
}
