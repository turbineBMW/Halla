//! Offline-first storage. Each node has two parts: `server`, exactly what Google last sent, and
//! `patch`, only the fields changed here since. What the user sees is the patch laid over the
//! server copy, so remote changes to other fields come through while an edit is waiting, and
//! fields Halla doesn't understand are never rebuilt or dropped.
//!
//! `rev` goes up with every local edit. An upload is only marked done if `rev` is still what it
//! was when sent, so typing during a sync is never lost.
use crate::{Error, Label, Note, NoteKind, Result, format::{Doc, Rich}, wire};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Value, json};
use std::{collections::{HashMap, HashSet}, path::Path};

const SCHEMA: &str = "
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS nodes (id TEXT PRIMARY KEY, parent TEXT NOT NULL, server TEXT, patch TEXT, rev INTEGER NOT NULL DEFAULT 0);
CREATE INDEX IF NOT EXISTS nodes_parent ON nodes(parent);
CREATE TABLE IF NOT EXISTS labels (id TEXT PRIMARY KEY, server TEXT, patch TEXT, rev INTEGER NOT NULL DEFAULT 0);
-- Text that lost to an edit made elsewhere, or that overwrote one. Kept so nothing is ever gone.
CREATE TABLE IF NOT EXISTS conflicts (id INTEGER PRIMARY KEY, node TEXT NOT NULL, at TEXT NOT NULL, ours TEXT, theirs TEXT);
-- Formatting of text notes: the document as Google has it, and what it should become. A note whose
-- document Halla can't format has a row without a section.
CREATE TABLE IF NOT EXISTS formats (note TEXT PRIMARY KEY, revision INTEGER, section TEXT, text TEXT NOT NULL DEFAULT '', attrs BLOB NOT NULL DEFAULT x'',
    want_text TEXT, want BLOB, rev INTEGER NOT NULL DEFAULT 0);
";

/// The steps between new list items, leaving room to move others in between.
const SORT_STEP: i64 = 10_000;

/// Seconds to leave formatting alone after Google refused it.
const FORMAT_RETRY: i64 = 300;

pub struct Store {
    db: Connection,
    /// SQLite's count of commits made by others, as of the last look.
    others: i64,
}

/// Local changes as sent, with the `rev` each had at that moment.
#[derive(Default)]
pub struct Pending {
    pub nodes: Vec<Sent>,
    pub labels: Vec<Sent>,
}

pub struct Sent { pub id: String, pub rev: i64, pub json: Value }

#[derive(Default, Debug, PartialEq)]
pub struct Applied { pub changed: usize, pub conflicts: usize }

/// A formatting change to send.
pub struct SentFormat { pub note: String, pub rev: i64, pub json: Value }

/// A row of `formats`.
struct Format { revision: Option<i64>, doc: Option<Doc>, want: Option<Rich>, rev: i64 }

impl Format {
    /// The formatting to show for `text`.
    fn visible(&self, text: &str) -> Vec<u8> {
        self.want.as_ref().or(self.doc.as_ref().map(|d| &d.rich)).map(|r| r.rebase(text).visible()).unwrap_or_default()
    }
}

struct Row { server: Option<Value>, patch: Option<Value>, rev: i64 }

impl Row {
    fn effective(&self) -> Value {
        let mut v = self.server.clone().unwrap_or_else(|| json!({}));
        if let Some(p) = &self.patch { wire::merge(&mut v, p); }
        v
    }
}

fn parse(s: Option<String>) -> Result<Option<Value>> {
    Ok(s.map(|s| serde_json::from_str(&s)).transpose()?)
}

fn row(tx: &Connection, table: &str, id: &str) -> Result<Option<Row>> {
    let found = tx.query_row(&format!("SELECT server, patch, rev FROM {table} WHERE id = ?1"), [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
    found.map(|(server, patch, rev)| Ok(Row { server: parse(server)?, patch: parse(patch)?, rev })).transpose()
}

/// Rows as (id, row), in a stable order with parents before their children.
fn rows(tx: &Connection, sql: &str, args: impl rusqlite::Params) -> Result<Vec<(String, Row)>> {
    let mut q = tx.prepare(sql)?;
    let raw = q.query_map(args, |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
    raw.into_iter().map(|(id, s, p, rev)| Ok((id, Row { server: parse(s)?, patch: parse(p)?, rev }))).collect()
}

const FORMATS: &str = "SELECT note, revision, section, text, attrs, want_text, want, rev FROM formats";

fn formats(tx: &Connection, filter: &str, args: impl rusqlite::Params) -> Result<HashMap<String, Format>> {
    let mut q = tx.prepare(&format!("{FORMATS} {filter}"))?;
    let all = q.query_map(args, |r| {
        let section: Option<String> = r.get(2)?;
        let (text, attrs): (String, Vec<u8>) = (r.get(3)?, r.get(4)?);
        let want: Option<(String, Vec<u8>)> = r.get::<_, Option<String>>(5)?.zip(r.get(6)?);
        Ok((r.get(0)?, Format {
            revision: r.get(1)?,
            doc: section.map(|section| Doc { section, rich: Rich::new(&text, &attrs) }),
            want: want.map(|(t, a)| Rich::new(&t, &a)),
            rev: r.get(7)?,
        }))
    })?.collect::<rusqlite::Result<_>>()?;
    Ok(all)
}

fn format_of(tx: &Connection, note: &str) -> Result<Option<Format>> { Ok(formats(tx, "WHERE note = ?1", [note])?.remove(note)) }

fn set_meta(tx: &Connection, key: &str, value: &str) -> Result<()> {
    tx.execute("INSERT INTO meta (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = ?2 WHERE value != ?2", [key, value])?;
    Ok(())
}

/// Add to a row's patch. Patches never contain `null`, which would mean "remove the field".
fn edit(tx: &Connection, table: &str, id: &str, change: &Value) -> Result<()> {
    let row = row(tx, table, id)?.ok_or_else(|| Error::NotFound(id.into()))?;
    let mut patch = row.patch.unwrap_or_else(|| json!({}));
    wire::merge(&mut patch, change);
    tx.execute(&format!("UPDATE {table} SET patch = ?2, rev = rev + 1 WHERE id = ?1"), params![id, patch.to_string()])?;
    Ok(())
}

fn insert(tx: &Connection, node: &Value) -> Result<()> {
    tx.execute("INSERT INTO nodes (id, parent, patch, rev) VALUES (?1, ?2, ?3, 1)", params![wire::str(node, "id"), wire::str(node, "parentId"), node.to_string()])?;
    Ok(())
}

fn conflict(tx: &Connection, id: &str, ours: Option<&Value>, theirs: Option<&Value>) -> Result<()> {
    tx.execute("INSERT INTO conflicts (node, at, ours, theirs) VALUES (?1, ?2, ?3, ?4)", params![id, wire::now(), ours.map(Value::to_string), theirs.map(Value::to_string)])?;
    Ok(())
}

fn others(db: &Connection) -> Result<i64> { Ok(db.query_row("PRAGMA data_version", [], |r| r.get(0))?) }

fn updated() -> Value { json!({"timestamps": {"updated": wire::now()}}) }

fn edited() -> Value {
    let now = wire::now();
    json!({"timestamps": {"updated": now, "userEdited": now}})
}

fn with(mut base: Value, extra: Value) -> Value { wire::merge(&mut base, &extra); base }

impl Store {
    pub fn open(path: &Path) -> Result<Self> { Self::init(Connection::open(path)?) }
    pub fn in_memory() -> Result<Self> { Self::init(Connection::open_in_memory()?) }

    fn init(db: Connection) -> Result<Self> {
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.execute_batch(SCHEMA)?;
        let others = others(&db)?;
        Ok(Self { db, others })
    }

    /// Whether another program, such as `halla` in a terminal, wrote here since the last call.
    pub fn changed_outside(&mut self) -> Result<bool> {
        let now = others(&self.db)?;
        Ok(std::mem::replace(&mut self.others, now) != now)
    }

    fn write<T>(&mut self, f: impl FnOnce(&Transaction) -> Result<T>) -> Result<T> {
        let tx = self.db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let result = f(&tx)?;
        tx.commit()?;
        Ok(result)
    }

    // ---- reading ----

    pub fn version(&self) -> Result<Option<String>> {
        self.meta("version")
    }

    fn meta(&self, key: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0)).optional()?)
    }

    pub fn labels(&self) -> Result<Vec<Label>> {
        let mut labels: Vec<Label> = rows(&self.db, "SELECT id, server, patch, rev FROM labels", [])?.into_iter()
            .map(|(id, r)| (id, r.effective())).filter(|(_, v)| !wire::deleted(v))
            .map(|(id, v)| Label { id, name: wire::str(&v, "name").into() }).collect();
        labels.sort_by_key(|l| l.name.to_lowercase());
        Ok(labels)
    }

    /// Every note, archived and trashed ones included, in Keep's manual order.
    pub fn notes(&self) -> Result<Vec<Note>> {
        let labels = self.labels()?;
        let mut tops = Vec::new();
        let mut children: HashMap<String, (Vec<Value>, bool)> = HashMap::new();
        for (_, r) in rows(&self.db, "SELECT id, server, patch, rev FROM nodes", [])? {
            let v = r.effective();
            let parent = wire::str(&v, "parentId");
            if parent == "root" {
                if !wire::deleted(&v) { tops.push((v, r.patch.is_some())); }
            } else {
                let entry = children.entry(parent.into()).or_default();
                entry.1 |= r.patch.is_some();
                if !wire::deleted(&v) { entry.0.push(v); }
            }
        }
        tops.sort_by(|(a, _), (b, _)| wire::sort(b).cmp(&wire::sort(a)).then_with(|| wire::str(a, "id").cmp(wire::str(b, "id"))));
        let formats = formats(&self.db, "", [])?;
        Ok(tops.into_iter().filter_map(|(v, pending)| {
            let (kids, kids_pending) = children.remove(wire::str(&v, "id")).unwrap_or_default();
            let note = Note::from_nodes(&v, kids, &labels, pending || kids_pending)?;
            let format = formats.get(&note.id);
            Some(formatted(note, format))
        }).collect())
    }

    pub fn note(&self, id: &str) -> Result<Note> {
        let top = row(&self.db, "nodes", id)?.ok_or_else(|| Error::NotFound(id.into()))?;
        let (mut kids, mut pending) = (Vec::new(), top.patch.is_some());
        for (_, r) in self.children(id)? {
            pending |= r.patch.is_some();
            let v = r.effective();
            if !wire::deleted(&v) { kids.push(v); }
        }
        let v = top.effective();
        if wire::deleted(&v) { return Err(Error::NotFound(id.into())); }
        let note = Note::from_nodes(&v, kids, &self.labels()?, pending).ok_or_else(|| Error::NotFound(id.into()))?;
        Ok(formatted(note, format_of(&self.db, id)?.as_ref()))
    }

    fn children(&self, id: &str) -> Result<Vec<(String, Row)>> {
        rows(&self.db, "SELECT id, server, patch, rev FROM nodes WHERE parent = ?1 ORDER BY id", [id])
    }

    /// Everything stored about a note, for studying the protocol: its node first, then its parts.
    pub fn raw(&self, id: &str) -> Result<Vec<Value>> {
        let top = row(&self.db, "nodes", id)?.ok_or_else(|| Error::NotFound(id.into()))?;
        let show = |r: Row| json!({"server": r.server, "patch": r.patch});
        Ok(std::iter::once(show(top)).chain(self.children(id)?.into_iter().map(|(_, r)| show(r))).collect())
    }

    /// Every raw node as Google sent it.
    pub fn server_nodes(&self) -> Result<Vec<Value>> {
        Ok(rows(&self.db, "SELECT id, server, patch, rev FROM nodes", [])?.into_iter().filter_map(|(_, r)| r.server).collect())
    }

    pub fn pending_count(&self) -> Result<usize> {
        Ok(self.db.query_row("SELECT (SELECT count(*) FROM nodes WHERE patch IS NOT NULL) + (SELECT count(*) FROM labels WHERE patch IS NOT NULL) + (SELECT count(*) FROM formats WHERE want IS NOT NULL)", [], |r| r.get::<_, i64>(0))? as usize)
    }

    pub fn conflict_count(&self) -> Result<usize> {
        Ok(self.db.query_row("SELECT count(*) FROM conflicts", [], |r| r.get::<_, i64>(0))? as usize)
    }

    // ---- editing ----

    /// A sort value above every other note's, so new notes come first.
    fn top_sort(&self) -> Result<String> {
        let highest = rows(&self.db, "SELECT id, server, patch, rev FROM nodes WHERE parent = 'root'", [])?.iter().map(|(_, r)| wire::sort(&r.effective())).max();
        Ok(highest.map_or(SORT_STEP, |h| h.saturating_add(SORT_STEP)).to_string())
    }

    pub fn create_note(&mut self, title: &str, text: &str) -> Result<String> {
        let note = with(wire::new_node("NOTE", "root"), json!({"sortValue": self.top_sort()?, "title": title, "color": "DEFAULT", "isArchived": false, "isPinned": false}));
        let id = wire::str(&note, "id").to_owned();
        let line = with(wire::new_node("LIST_ITEM", &id), json!({"text": text, "checked": false}));
        self.write(|tx| { insert(tx, &note)?; insert(tx, &line) })?;
        Ok(id)
    }

    pub fn create_list(&mut self, title: &str, items: &[&str]) -> Result<String> {
        let list = with(wire::new_node("LIST", "root"), json!({"sortValue": self.top_sort()?, "title": title, "color": "DEFAULT", "isArchived": false, "isPinned": false}));
        let id = wire::str(&list, "id").to_owned();
        self.write(|tx| insert(tx, &list))?;
        for item in items { self.add_item(&id, item, None)?; }
        Ok(id)
    }

    pub fn set_title(&mut self, note: &str, title: &str) -> Result<()> {
        self.write(|tx| edit(tx, "nodes", note, &with(edited(), json!({"title": title}))))
    }

    /// Replace the body of a text note, keeping its formatting where the text stays.
    pub fn set_text(&mut self, note: &str, text: &str) -> Result<()> {
        let old = self.note(note)?;
        let attrs = Rich::new(&old.text, &old.format).rebase(text).attrs;
        self.set_body(note, text, &attrs)
    }

    /// Replace the body of a text note and its formatting: attributes for each character and the
    /// end, or none for plain text.
    pub fn set_body(&mut self, note: &str, text: &str, attrs: &[u8]) -> Result<()> {
        let old = self.note(note)?;
        if old.text != text { self.write_text(note, text)?; }
        let want = Rich::new(text, attrs);
        let plain = want.visible().is_empty();
        self.write(|tx| {
            // Nothing to keep track of for a note that never had formatting.
            let known = format_of(tx, note)?.is_some_and(|f| f.want.is_some() || f.doc.is_some_and(|d| !d.rich.visible().is_empty()));
            if plain && !known { return Ok(()); }
            tx.execute("INSERT INTO formats (note, want_text, want, rev) VALUES (?1, ?2, ?3, 1)
                        ON CONFLICT(note) DO UPDATE SET want_text = ?2, want = ?3, rev = rev + 1", params![note, want.text, want.attrs])?;
            Ok(())
        })
    }

    /// Some old notes keep their text in several parts; they become one.
    fn write_text(&mut self, note: &str, text: &str) -> Result<()> {
        let mut lines: Vec<Value> = self.children(note)?.iter().map(|(_, r)| r.effective()).filter(|v| v["type"] == "LIST_ITEM" && !wire::deleted(v)).collect();
        lines.sort_by_key(|v| std::cmp::Reverse(wire::sort(v)));
        self.write(|tx| {
            match lines.first() {
                Some(first) => edit(tx, "nodes", wire::str(first, "id"), &with(edited(), json!({"text": text})))?,
                None => insert(tx, &with(wire::new_node("LIST_ITEM", note), json!({"text": text, "checked": false})))?,
            }
            for extra in lines.iter().skip(1) {
                edit(tx, "nodes", wire::str(extra, "id"), &json!({"timestamps": {"deleted": wire::now()}}))?;
            }
            edit(tx, "nodes", note, &edited())
        })
    }

    /// Add an item at the end of a list, or at the end of the items under `parent`.
    pub fn add_item(&mut self, list: &str, text: &str, parent: Option<&str>) -> Result<String> {
        let lowest = self.children(list)?.iter().map(|(_, r)| r.effective()).filter(|v| !wire::deleted(v)).map(|v| wire::sort(&v)).min();
        let mut item = with(wire::new_node("LIST_ITEM", list), json!({"text": text, "checked": false, "superListItemId": parent.unwrap_or_default()}));
        if let Some(lowest) = lowest { item["sortValue"] = json!((lowest - SORT_STEP).to_string()); }
        self.write(|tx| { insert(tx, &item)?; edit(tx, "nodes", list, &edited()) })?;
        Ok(wire::str(&item, "id").into())
    }

    /// The live items of `list` directly under `parent` (or at the top level), highest first.
    fn siblings(&self, list: &str, parent: Option<&str>) -> Result<Vec<(String, i64)>> {
        let note = self.note(list)?;
        let sorts: HashMap<String, i64> = self.children(list)?.into_iter().map(|(id, r)| { let s = wire::sort(&r.effective()); (id, s) }).collect();
        Ok(note.items.into_iter().filter(|i| i.parent.as_deref() == parent).map(|i| { let s = sorts[&i.id]; (i.id, s) }).collect())
    }

    /// A sort value that puts an item at `index` among `siblings`, spreading them out when there
    /// is no room between two.
    fn make_room(tx: &Connection, siblings: &[(String, i64)], index: usize) -> Result<i64> {
        let above = index.checked_sub(1).map(|i| siblings[i].1);
        let below = siblings.get(index).map(|s| s.1);
        match (above, below) {
            (None, None) => return Ok(rand::random_range(1_000_000_000i64..10_000_000_000)),
            (None, Some(b)) => return Ok(b + SORT_STEP),
            (Some(a), None) => return Ok(a - SORT_STEP),
            (Some(a), Some(b)) if a - b >= 2 => return Ok(b + (a - b) / 2),
            _ => {}
        }
        let top = siblings[0].1 + (siblings.len() as i64 + 1) * SORT_STEP;
        for (i, (id, _)) in siblings.iter().enumerate() {
            let slot = i + usize::from(i >= index);
            edit(tx, "nodes", id, &with(updated(), json!({"sortValue": (top - slot as i64 * SORT_STEP).to_string()})))?;
        }
        Ok(top - index as i64 * SORT_STEP)
    }

    /// Add an item right below `after`: as its first sub-item if it has any, else beside it.
    pub fn insert_item(&mut self, list: &str, after: &str, text: &str) -> Result<String> {
        let note = self.note(list)?;
        let this = note.items.iter().find(|i| i.id == after).ok_or_else(|| Error::NotFound(after.into()))?;
        let has_children = note.items.iter().any(|i| i.parent.as_deref() == Some(after) && !i.checked);
        let parent = if has_children { Some(after) } else { this.parent.as_deref() };
        let siblings = self.siblings(list, parent)?;
        let index = if has_children { 0 } else { siblings.iter().position(|(id, _)| id == after).map_or(siblings.len(), |i| i + 1) };
        let mut item = with(wire::new_node("LIST_ITEM", list), json!({"text": text, "checked": false, "superListItemId": parent.unwrap_or_default()}));
        self.write(|tx| {
            item["sortValue"] = json!(Self::make_room(tx, &siblings, index)?.to_string());
            insert(tx, &item)?;
            edit(tx, "nodes", list, &edited())
        })?;
        Ok(wire::str(&item, "id").into())
    }

    /// Move an item, and what is under it, to just above `before`. It becomes a sub-item if
    /// `before` is one, unless it has sub-items itself: Keep has only two levels.
    pub fn move_item(&mut self, list: &str, item: &str, before: &str) -> Result<()> {
        if item == before { return Ok(()); }
        let note = self.note(list)?;
        let find = |id: &str| note.items.iter().find(|i| i.id == id).ok_or_else(|| Error::NotFound(id.into()));
        find(item)?;
        let target = find(before)?;
        if target.parent.as_deref() == Some(item) { return Ok(()); }
        let has_children = note.items.iter().any(|i| i.parent.as_deref() == Some(item));
        let (parent, before) = if has_children { (None, target.parent.as_deref().unwrap_or(before)) } else { (target.parent.as_deref(), before) };
        if before == item { return Ok(()); }
        let mut siblings = self.siblings(list, parent)?;
        siblings.retain(|(id, _)| id != item);
        let index = siblings.iter().position(|(id, _)| id == before).unwrap_or(siblings.len());
        self.write(|tx| {
            let sort = Self::make_room(tx, &siblings, index)?;
            edit(tx, "nodes", item, &with(edited(), json!({"sortValue": sort.to_string(), "superListItemId": parent.unwrap_or_default()})))?;
            edit(tx, "nodes", list, &edited())
        })
    }

    /// Move an item, and what is under it, to the end of the list.
    pub fn move_item_to_end(&mut self, list: &str, item: &str) -> Result<()> {
        let mut siblings = self.siblings(list, None)?;
        siblings.retain(|(id, _)| id != item);
        self.write(|tx| {
            let sort = Self::make_room(tx, &siblings, siblings.len())?;
            edit(tx, "nodes", item, &with(edited(), json!({"sortValue": sort.to_string(), "superListItemId": ""})))?;
            edit(tx, "nodes", list, &edited())
        })
    }

    fn edit_item(&mut self, list: &str, item: &str, change: Value) -> Result<()> {
        self.write(|tx| { edit(tx, "nodes", item, &with(edited(), change))?; edit(tx, "nodes", list, &edited()) })
    }

    pub fn set_item_text(&mut self, list: &str, item: &str, text: &str) -> Result<()> {
        self.edit_item(list, item, json!({"text": text}))
    }

    /// Check or uncheck an item the way Keep does: checking one checks everything under it, and
    /// unchecking an indented one unchecks its parent. (Keep ignores a check on its own otherwise.)
    pub fn set_checked(&mut self, list: &str, item: &str, checked: bool) -> Result<()> {
        let note = self.note(list)?;
        let this = note.items.iter().find(|i| i.id == item).ok_or_else(|| Error::NotFound(item.into()))?;
        let related = note.items.iter().filter(|i| if checked { i.parent.as_deref() == Some(item) } else { this.parent.as_ref() == Some(&i.id) });
        let ids: Vec<&str> = std::iter::once(item).chain(related.filter(|i| i.checked != checked).map(|i| i.id.as_str())).collect();
        self.write(|tx| {
            for id in &ids { edit(tx, "nodes", id, &with(edited(), json!({"checked": checked})))?; }
            edit(tx, "nodes", list, &edited())
        })
    }

    /// Indent an item, as the last one under a top-level one, or with `None` bring it back out,
    /// right below the one it was under.
    pub fn set_item_parent(&mut self, list: &str, item: &str, parent: Option<&str>) -> Result<()> {
        let note = self.note(list)?;
        let old = note.items.into_iter().find(|i| i.id == item).ok_or_else(|| Error::NotFound(item.into()))?.parent;
        if old.as_deref() == parent { return Ok(()); }
        let siblings = self.siblings(list, parent)?;
        let index = siblings.iter().position(|(id, _)| Some(id) == old.as_ref()).map_or(siblings.len(), |i| i + 1);
        self.write(|tx| {
            let sort = Self::make_room(tx, &siblings, index)?;
            edit(tx, "nodes", item, &with(edited(), json!({"sortValue": sort.to_string(), "superListItemId": parent.unwrap_or_default()})))?;
            edit(tx, "nodes", list, &edited())
        })
    }

    /// Delete an item. What was indented under it moves out rather than going with it.
    pub fn delete_item(&mut self, list: &str, item: &str) -> Result<()> {
        let under: Vec<String> = self.note(list)?.items.into_iter().filter(|i| i.parent.as_deref() == Some(item)).map(|i| i.id).collect();
        // Each goes right below this one, so the last goes first.
        for child in under.iter().rev() { self.set_item_parent(list, child, None)?; }
        self.edit_item(list, item, json!({"timestamps": {"deleted": wire::now()}}))
    }

    pub fn set_color(&mut self, note: &str, color: &str) -> Result<()> {
        self.write(|tx| edit(tx, "nodes", note, &with(edited(), json!({"color": color}))))
    }

    pub fn set_pinned(&mut self, note: &str, pinned: bool) -> Result<()> {
        // As in Keep, a pinned note can't stay archived.
        let change = if pinned { json!({"isPinned": true, "isArchived": false}) } else { json!({"isPinned": false}) };
        self.write(|tx| edit(tx, "nodes", note, &with(updated(), change)))
    }

    pub fn set_archived(&mut self, note: &str, archived: bool) -> Result<()> {
        let change = if archived { json!({"isArchived": true, "isPinned": false}) } else { json!({"isArchived": false}) };
        self.write(|tx| edit(tx, "nodes", note, &with(updated(), change)))
    }

    pub fn set_trashed(&mut self, note: &str, trashed: bool) -> Result<()> {
        let at = if trashed { wire::now() } else { wire::EPOCH.into() };
        self.write(|tx| edit(tx, "nodes", note, &with(updated(), json!({"timestamps": {"trashed": at}}))))
    }

    /// Delete for good, skipping the trash.
    pub fn delete_note(&mut self, note: &str) -> Result<()> {
        self.write(|tx| edit(tx, "nodes", note, &with(updated(), json!({"timestamps": {"deleted": wire::now()}}))))
    }

    pub fn set_label(&mut self, note: &str, label: &str, on: bool) -> Result<()> {
        let deleted = if on { wire::EPOCH.into() } else { wire::now() };
        self.write(|tx| edit(tx, "nodes", note, &with(updated(), json!({"labelIds": [{"labelId": label, "deleted": deleted}]}))))
    }

    pub fn create_label(&mut self, name: &str) -> Result<String> {
        if let Some(l) = self.labels()?.into_iter().find(|l| l.name.to_lowercase() == name.to_lowercase()) { return Ok(l.id); }
        let (id, now) = (wire::label_id(), wire::now());
        let label = json!({"mainId": id, "name": name, "lastMerged": wire::EPOCH, "timestamps": {"kind": "notes#timestamps", "created": now, "updated": now, "userEdited": now}});
        self.write(|tx| { tx.execute("INSERT INTO labels (id, patch, rev) VALUES (?1, ?2, 1)", params![id, label.to_string()])?; Ok(()) })?;
        Ok(id)
    }

    pub fn rename_label(&mut self, label: &str, name: &str) -> Result<()> {
        if self.labels()?.iter().any(|l| l.id != label && l.name.to_lowercase() == name.to_lowercase()) { return Err(Error::LabelExists); }
        self.write(|tx| edit(tx, "labels", label, &with(edited(), json!({"name": name}))))
    }

    pub fn delete_label(&mut self, label: &str) -> Result<()> {
        let on: Vec<String> = self.notes()?.into_iter().filter(|n| n.labels.iter().any(|l| l.id == label)).map(|n| n.id).collect();
        for note in on { self.set_label(&note, label, false)?; }
        self.write(|tx| edit(tx, "labels", label, &with(updated(), json!({"timestamps": {"deleted": wire::now()}}))))
    }

    // ---- syncing ----

    /// What needs uploading, as complete nodes.
    pub fn pending(&self) -> Result<Pending> {
        let mut nodes = Vec::new();
        // Notes go before their parts, so the server always knows the parent.
        for (id, r) in rows(&self.db, "SELECT id, server, patch, rev FROM nodes WHERE patch IS NOT NULL ORDER BY parent != 'root', id", [])? {
            let mut v = r.effective();
            let o = v.as_object_mut().ok_or(Error::Protocol("stored node is not an object"))?;
            // A server copy marked `moved` has no usable base version.
            if o.remove("moved").is_some() { o.remove("baseVersion"); }
            let is_item = o.get("type").is_some_and(|t| t == "LIST_ITEM");
            // Leave out text that wasn't edited: Keep would take it as an edit and undo a newer one.
            if is_item && r.server.is_some() && r.patch.as_ref().is_some_and(|p| p.get("text").is_none()) { o.remove("text"); }
            if is_item && !o.contains_key("parentServerId")
                && let Some(parent) = row(&self.db, "nodes", o["parentId"].as_str().unwrap_or_default())?
                && let Some(sid) = parent.server.as_ref().and_then(|p| p.get("serverId")) {
                    o.insert("parentServerId".into(), sid.clone());
                }
            nodes.push(Sent { id, rev: r.rev, json: v });
        }
        let labels = rows(&self.db, "SELECT id, server, patch, rev FROM labels ORDER BY id", [])?;
        // Keep takes labels all together or not at all.
        let any = labels.iter().any(|(_, r)| r.patch.is_some());
        let labels = if any { labels.into_iter().map(|(id, r)| Sent { id, rev: r.rev, json: r.effective() }).collect() } else { Vec::new() };
        Ok(Pending { nodes, labels })
    }

    // ---- syncing formatting ----

    pub fn format_version(&self) -> Result<Option<String>> { self.meta("format_version") }

    /// Whether formatting may have changed, here or elsewhere, since the last look.
    pub fn formats_waiting(&self) -> Result<bool> {
        let failed: i64 = self.meta("format_failed")?.and_then(|s| s.parse().ok()).unwrap_or(0);
        if (0..FORMAT_RETRY).contains(&(jiff::Timestamp::now().as_second() - failed)) { return Ok(false); }
        Ok(self.meta("format_version")?.is_none() || self.meta("format_stale")?.is_some()
            || self.db.query_row("SELECT EXISTS (SELECT 1 FROM formats WHERE want IS NOT NULL)", [], |r| r.get(0))?)
    }

    /// The look is over. After a failure, the next one waits a while.
    pub fn formats_checked(&mut self, ok: bool) -> Result<()> {
        self.write(|tx| {
            if !ok { return set_meta(tx, "format_failed", &jiff::Timestamp::now().as_second().to_string()); }
            tx.execute("DELETE FROM meta WHERE key IN ('format_stale', 'format_failed')", [])?;
            Ok(())
        })
    }

    /// Take in one page of documents. `full` marks a download from the beginning. `None` means a
    /// change couldn't be followed, and everything has to be downloaded again.
    pub fn apply_formats(&mut self, page: &Value, full: bool) -> Result<Option<usize>> {
        self.write(|tx| {
            let mut changed = 0;
            for node in page["nodes"].as_array().into_iter().flatten() {
                let id = wire::str(node, "id");
                if node.get("parentId").is_none() { tx.execute("DELETE FROM formats WHERE note = ?1", [id])?; continue; }
                let Some(changes) = node.get("serverChanges") else { continue };
                let old = format_of(tx, id)?;
                let (mut doc, mut revision) = old.as_ref().map_or((None, None), |f| (f.doc.clone(), f.revision));
                let number = |v: &Value| v.as_str().and_then(|s| s.parse::<i64>().ok());
                if let Some(snapshot) = changes.get("snapshot") {
                    (doc, revision) = (Doc::from_snapshot(&snapshot["serializedChunks"]), number(&snapshot["revision"]));
                }
                for change in changes["changes"].as_array().into_iter().flatten() {
                    let Some(to) = number(&change["revision"]) else { return Err(Error::Protocol("a change without a revision")) };
                    if revision.is_some_and(|have| to <= have) { continue; }
                    let command = change["serializedCommand"].as_str().and_then(|s| serde_json::from_str::<Value>(s).ok());
                    let followed = match (&mut doc, command) {
                        (Some(d), Some(c)) if revision == Some(to - 1) => d.apply(&c).is_some(),
                        // Lists have no formatting to keep up with.
                        (None, _) => revision.is_some() && node["type"] == "LIST",
                        _ => false,
                    };
                    if !followed {
                        if !full { return Ok(None); }
                        doc = None;
                    }
                    revision = Some(to);
                }
                let mut want = old.as_ref().and_then(|f| f.want.clone());
                if let (Some(w), Some(before), Some(after)) = (&want, old.as_ref().and_then(|f| f.doc.as_ref()), &doc) { want = Some(w.merge(&before.rich, &after.rich)); }
                if old.and_then(|f| f.doc) != doc { changed += 1; }
                let (section, text, attrs) = doc.map_or((None, String::new(), Vec::new()), |d| (Some(d.section), d.rich.text, d.rich.attrs));
                tx.execute("INSERT INTO formats (note, revision, section, text, attrs) VALUES (?1, ?2, ?3, ?4, ?5)
                            ON CONFLICT(note) DO UPDATE SET revision = ?2, section = ?3, text = ?4, attrs = ?5, want = ?6", params![id, revision, section, text, attrs, want.map(|w| w.attrs)])?;
            }
            let version = page["toVersion"].as_str().filter(|v| !v.is_empty()).ok_or(Error::Protocol("a page without a version"))?;
            set_meta(tx, "format_version", version)?;
            Ok(Some(changed))
        })
    }

    /// Local formatting as changes to the documents. What is already so on the server is done.
    pub fn pending_formats(&mut self) -> Result<Vec<SentFormat>> {
        self.write(|tx| {
            let mut out = Vec::new();
            for (note, f) in formats(tx, "WHERE want IS NOT NULL", [])? {
                let Some(want) = &f.want else { continue };
                // Meant for text typed since the upload; it goes along with the next one.
                if rows(tx, "SELECT id, server, patch, rev FROM nodes WHERE parent = ?1 AND patch IS NOT NULL", [&note])?.iter().any(|(_, r)| r.patch.as_ref().is_some_and(|p| p.get("text").is_some())) { continue; }
                let Some(node) = row(tx, "nodes", &note)? else {
                    // The note is gone, so this would wait forever.
                    tx.execute("DELETE FROM formats WHERE note = ?1", [&note])?;
                    continue;
                };
                // Not uploaded yet.
                let Some(mut json) = node.server else { continue };
                let (doc, revision) = match (&f.doc, f.revision) {
                    (Some(d), Some(r)) => (d, r),
                    (None, None) => continue,
                    _ => {
                        tracing::warn!("note {note} can't have formatting");
                        discard(tx, &note, f.rev)?;
                        continue;
                    }
                };
                let commands = doc.commands(&want.rebase(&doc.rich.text));
                if commands.is_empty() { discard(tx, &note, f.rev)?; continue; }
                if let Some(o) = json.as_object_mut() { for k in ["moved", "baseVersion", "baseNoteRevision"] { o.remove(k); } }
                wire::merge(&mut json, &edited());
                json["clientChanges"] = json!({
                    "clientRevision": revision.to_string(),
                    "commandBundles": [{"sessionId": rand::random_range(1..i64::MAX).to_string(), "requestId": "0", "serializedCommands": serde_json::to_string(&commands)?}],
                });
                out.push(SentFormat { note, rev: f.rev, json });
            }
            Ok(out)
        })
    }

    /// The server has taken (or will never take) this formatting.
    pub fn format_done(&mut self, sent: &SentFormat) -> Result<()> { self.write(|tx| discard(tx, &sent.note, sent.rev)) }

    /// Forget where we were, so the next look downloads every document.
    pub fn forget_format_version(&mut self) -> Result<()> {
        self.write(|tx| { tx.execute("DELETE FROM meta WHERE key = 'format_version'", [])?; Ok(()) })
    }

    /// Apply one page from the server, along with marking what was `sent` with it as done.
    pub fn apply(&mut self, page: &Value, sent: &Pending) -> Result<Applied> {
        self.write(|tx| apply(tx, page, sent))
    }

    /// Replace the server copy with a complete download. Local edits stay on top; edits to notes
    /// that no longer exist are kept as conflicts.
    pub fn replace(&mut self, pages: &[Value]) -> Result<Applied> {
        self.write(|tx| {
            let mut total = Applied::default();
            for page in pages {
                let a = apply(tx, page, &Pending::default())?;
                total.changed += a.changed;
                total.conflicts += a.conflicts;
            }
            let seen: HashSet<&str> = pages.iter().flat_map(|p| p["nodes"].as_array().into_iter().flatten()).filter(|n| n.get("parentId").is_some()).map(|n| wire::str(n, "id")).collect();
            for (id, r) in rows(tx, "SELECT id, server, patch, rev FROM nodes WHERE server IS NOT NULL", [])? {
                if !seen.contains(id.as_str()) { total.conflicts += remove(tx, &id, &r)?; total.changed += 1; }
            }
            Ok(total)
        })
    }
}

/// Formatting not changed again since `rev` is no longer waiting.
fn discard(tx: &Connection, note: &str, rev: i64) -> Result<()> {
    tx.execute("UPDATE formats SET want = NULL, want_text = NULL WHERE note = ?1 AND rev = ?2", params![note, rev])?;
    Ok(())
}

fn formatted(mut note: Note, format: Option<&Format>) -> Note {
    if let Some(f) = format.filter(|_| note.kind == NoteKind::Text) {
        note.format = f.visible(&note.text);
        note.pending |= f.want.is_some();
    }
    note
}

/// Drop a node the server no longer has. Returns how many conflicts that made.
fn remove(tx: &Connection, id: &str, r: &Row) -> Result<usize> {
    let ours = r.effective();
    // Only edits worth keeping count: not our own deletion.
    let lost = r.patch.is_some() && !wire::deleted(&ours);
    if lost { conflict(tx, id, Some(&ours), None)?; }
    forget(tx, id)?;
    Ok(lost as usize)
}

fn forget(tx: &Connection, id: &str) -> Result<()> {
    tx.execute("DELETE FROM nodes WHERE id = ?1", [id])?;
    tx.execute("DELETE FROM formats WHERE note = ?1", [id])?;
    Ok(())
}

fn apply(tx: &Connection, page: &Value, sent: &Pending) -> Result<Applied> {
    let nodes = page["nodes"].as_array().map(Vec::as_slice).unwrap_or_default();
    if let Some(n) = nodes.iter().find(|n| n.get("mergeConflict").is_some()) {
        return Err(Error::MergeConflict(wire::str(n, "id").into()));
    }
    let mut applied = Applied::default();
    let mut acks: HashMap<&str, i64> = sent.nodes.iter().map(|s| (s.id.as_str(), s.rev)).collect();
    for node in nodes {
        let id = wire::str(node, "id");
        if id.is_empty() { return Err(Error::Protocol("a note without an ID")); }
        let old = row(tx, "nodes", id)?;
        let ack = acks.remove(id);
        applied.changed += 1;
        // A node without a parent is gone.
        if node.get("parentId").is_none() {
            if let Some(old) = old {
                applied.conflicts += remove(tx, id, &old)?;
                for (kid, r) in rows(tx, "SELECT id, server, patch, rev FROM nodes WHERE parent = ?1", [id])? { applied.conflicts += remove(tx, &kid, &r)?; }
            }
            continue;
        }
        let mut new = node.clone();
        let (mut patch, rev) = (None, old.as_ref().map_or(0, |r| r.rev));
        if let Some(old) = &old {
            // The server may leave these out of an update when they haven't changed.
            if let Some(before) = &old.server {
                for key in ["serverId", "text", "sortValue", "baseVersion", "timestamps"] {
                    if new.get(key).is_none() && let Some(v) = before.get(key) { new[key] = v.clone(); }
                }
            }
            if let Some(ours) = &old.patch {
                let done = ack == Some(old.rev);
                // Text changed on both sides. Whichever stays, keep a copy of both.
                let clash = ["title", "text"].iter().any(|k| match (ours.get(k), node.get(k)) {
                    (Some(ours), Some(theirs)) if ours != theirs => ack.is_some() && done || ack.is_none() && old.server.as_ref().is_some_and(|b| b.get(k) != Some(theirs)),
                    _ => false,
                });
                if clash { conflict(tx, id, Some(&old.effective()), Some(node))?; applied.conflicts += 1; }
                if !done { patch = Some(ours.to_string()); }
            }
        }
        if wire::deleted(&new) && patch.is_none() {
            forget(tx, id)?;
            continue;
        }
        tx.execute("INSERT INTO nodes (id, parent, server, patch, rev) VALUES (?1, ?2, ?3, ?4, ?5)
                    ON CONFLICT(id) DO UPDATE SET parent = ?2, server = ?3, patch = ?4",
            params![id, wire::str(&new, "parentId"), new.to_string(), patch, rev])?;
    }
    // Accepted without being repeated back: what we sent is now what the server has.
    for (id, rev) in acks {
        let Some(r) = row(tx, "nodes", id)?.filter(|r| r.rev == rev) else { continue };
        let v = r.effective();
        if wire::deleted(&v) { forget(tx, id)?; }
        else { tx.execute("UPDATE nodes SET server = ?2, patch = NULL WHERE id = ?1", params![id, v.to_string()])?; }
    }
    for s in &sent.labels {
        let Some(r) = row(tx, "labels", &s.id)?.filter(|r| r.rev == s.rev) else { continue };
        let v = r.effective();
        if wire::deleted(&v) { tx.execute("DELETE FROM labels WHERE id = ?1", [&s.id])?; }
        else { tx.execute("UPDATE labels SET server = ?2, patch = NULL WHERE id = ?1", params![s.id, v.to_string()])?; }
    }
    // The label list is always complete when present: what isn't in it is gone.
    if let Some(labels) = page["userInfo"]["labels"].as_array() {
        let ids: HashSet<&str> = labels.iter().map(|l| wire::str(l, "mainId")).collect();
        for (id, r) in rows(tx, "SELECT id, server, patch, rev FROM labels", [])? {
            if r.patch.is_none() && !ids.contains(id.as_str()) { tx.execute("DELETE FROM labels WHERE id = ?1", [id])?; }
        }
        for l in labels {
            tx.execute("INSERT INTO labels (id, server) VALUES (?1, ?2) ON CONFLICT(id) DO UPDATE SET server = ?2", params![wire::str(l, "mainId"), l.to_string()])?;
        }
    }
    let version = page["toVersion"].as_str().filter(|v| !v.is_empty()).ok_or(Error::Protocol("a page without a version"))?;
    set_meta(tx, "version", version)?;
    // A change of formatting alone also shows up here, as a note with a newer revision.
    if applied.changed > 0 || !sent.nodes.is_empty() { set_meta(tx, "format_stale", "1")?; }
    Ok(applied)
}
