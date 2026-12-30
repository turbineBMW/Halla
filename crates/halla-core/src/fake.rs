//! A stand-in for the server, for tests (feature `fake`).
use crate::{Error, Result, client::{Remote, Upload}, format::{Doc, Rich}};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Mutex};

/// Keeps nodes like the real server: assigns server IDs, echoes uploads, sends what is newer.
#[derive(Default)]
pub struct Fake { pub state: Mutex<State> }
#[derive(Default)]
pub struct State {
    pub nodes: Vec<(u64, Value)>,
    pub version: u64,
    pub labels: Vec<Value>,
    pub uploads: Vec<Upload>,
    /// Ask for a full download once.
    pub force_resync: bool,
    /// Accept uploads without repeating them back.
    pub silent: bool,
    /// Nodes per page; 0 for no limit.
    pub page: usize,
    pub documents: HashMap<String, Document>,
    pub document_uploads: usize,
    /// Refuse this many uploads of formatting.
    pub refuse: usize,
}

/// A note's formatted document, with every command that made it and the version it came with.
pub struct Document { pub doc: Doc, log: Vec<(u64, Value)> }

impl Document {
    /// Merge in a new plain text, like the server does.
    fn set_text(&mut self, version: u64, text: &str) {
        let (old, new): (Vec<char>, Vec<char>) = (self.doc.rich.text.chars().collect(), text.chars().collect());
        let head = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
        let tail = old[head..].iter().rev().zip(new[head..].iter().rev()).take_while(|(a, b)| a == b).count();
        let units = |c: &[char]| c.iter().map(|c| c.len_utf16()).sum::<usize>();
        let (at, gone) = (units(&old[..head]) + 1, units(&old[head..old.len() - tail]));
        let nested = |c: Value| json!(["docs-nestedModel", ["text", 1, self.doc.section], c]);
        let mut all = Vec::new();
        if gone > 0 { all.push(nested(json!({"ty": "ds", "si": at, "ei": at + gone - 1}))); }
        if new.len() > head + tail { all.push(nested(json!({"ty": "is", "ibi": at, "s": new[head..new.len() - tail].iter().collect::<String>()}))); }
        if !all.is_empty() { self.run(version, json!(["docs-mlti", all])); }
    }

    fn run(&mut self, version: u64, command: Value) {
        self.doc.apply(&command).expect("a valid command");
        self.log.push((version, command));
    }

    fn json(&self, since: u64) -> Value {
        if since > 0 {
            let changes: Vec<Value> = self.log.iter().enumerate().filter(|(_, (v, _))| *v > since)
                .map(|(i, (_, c))| json!({"revision": (i + 1).to_string(), "serializedCommand": c.to_string()})).collect();
            return json!({"changes": changes});
        }
        let mut blank = Doc::new(&self.doc.section);
        let mut all = vec![json!(["sct-add", 0, blank.section, "txt"])];
        let text = &self.doc.rich.text;
        if !text.is_empty() { all.push(json!(["docs-nestedModel", ["text", 1, blank.section], {"ty": "is", "ibi": 1, "s": text}])); }
        blank.rich = Rich::new(text, &[]);
        all.extend(blank.commands(&self.doc.rich));
        json!({"snapshot": {"revision": self.log.len().to_string(), "serializedChunks": [json!(all).to_string()]}})
    }
}

impl Fake {
    pub fn put(&self, node: Value) {
        let mut s = self.state.lock().unwrap();
        s.version += 1;
        let (v, id) = (s.version, node["id"].clone());
        s.nodes.retain(|(_, n)| n["id"] != id);
        if node["type"] == "LIST_ITEM" && let Some(note) = node["parentId"].as_str()
            && s.nodes.iter().any(|(_, n)| n["id"] == note && n["type"] == "NOTE") {
                s.documents.entry(note.into()).or_insert_with(|| Document { doc: Doc::new("sct.x"), log: Vec::new() }).set_text(v, node["text"].as_str().unwrap_or_default());
                // The note counts as changed along with its text.
                if let Some(top) = s.nodes.iter_mut().find(|(_, n)| n["id"] == note) { top.0 = v; }
            }
        s.nodes.push((v, node));
    }
    pub fn get(&self, id: &str) -> Value { self.state.lock().unwrap().nodes.iter().find(|(_, n)| n["id"] == id).map(|(_, n)| n.clone()).unwrap_or_default() }
    /// Change a node the way another device would.
    pub fn edit(&self, id: &str, f: impl FnOnce(&mut Value)) { let mut n = self.get(id); f(&mut n); self.put(n); }
    /// Change formatting the way another device would.
    pub fn format(&self, note: &str, attrs: &[u8]) {
        let commands = { let s = self.state.lock().unwrap(); let d = &s.documents[note].doc; d.commands(&Rich::new(&d.rich.text, attrs)) };
        self.run(note, commands);
    }
    fn run(&self, note: &str, commands: Vec<Value>) {
        let mut s = self.state.lock().unwrap();
        s.version += 1;
        let v = s.version;
        let d = s.documents.get_mut(note).expect("a document");
        for c in commands { d.run(v, c); }
        if let Some(top) = s.nodes.iter_mut().find(|(_, n)| n["id"] == note) { top.0 = v; }
    }

    fn documents(&self, upload: Upload) -> Result<Value> {
        let since: u64 = upload.version.as_deref().map_or(0, |v| v.parse().unwrap());
        for n in &upload.nodes {
            let id = n["id"].as_str().unwrap();
            {
                let mut s = self.state.lock().unwrap();
                s.document_uploads += 1;
                if s.refuse > 0 { s.refuse -= 1; return Err(Error::Api { code: 400, message: "Invalid Value".into() }); }
                assert_eq!(n["clientChanges"]["clientRevision"], s.documents[id].log.len().to_string(), "nothing else was going on");
            }
            for b in n["clientChanges"]["commandBundles"].as_array().unwrap() { self.run(id, serde_json::from_str(b["serializedCommands"].as_str().unwrap()).unwrap()); }
        }
        let s = self.state.lock().unwrap();
        let nodes: Vec<Value> = s.nodes.iter().filter(|(v, n)| *v > since && n["type"] != "LIST_ITEM").map(|(_, n)| {
            let mut n = n.clone();
            if let Some(d) = s.documents.get(n["id"].as_str().unwrap()) { n["serverChanges"] = d.json(since); }
            n
        }).collect();
        Ok(json!({"toVersion": s.version.to_string(), "nodes": nodes}))
    }

    pub fn line(&self, note: &str) -> Value { self.state.lock().unwrap().nodes.iter().find(|(_, n)| n["parentId"] == note).unwrap().1.clone() }
}

impl Remote for Fake {
    async fn changes(&self, upload: Upload) -> Result<Value> {
        if upload.documents { return self.documents(upload); }
        let since: u64 = upload.version.as_deref().map_or(0, |v| v.parse().unwrap());
        for n in &upload.nodes {
            let (mut n, id) = (n.clone(), n["id"].as_str().unwrap().to_owned());
            let old = self.get(&id);
            if n.get("text").is_none() && let Some(t) = old.get("text") { n["text"] = t.clone(); }
            n["serverId"] = json!(format!("srv-{id}"));
            self.put(n);
        }
        let mut s = self.state.lock().unwrap();
        if !upload.labels.is_empty() { s.labels = upload.labels.clone(); }
        s.uploads.push(upload.clone());
        if std::mem::take(&mut s.force_resync) { return Ok(json!({"forceFullResync": true, "toVersion": "0"})); }
        let limit = if s.page == 0 { usize::MAX } else { s.page };
        let mut newer: Vec<_> = s.nodes.iter().filter(|(v, _)| *v > since).cloned().collect();
        newer.sort_by_key(|(v, _)| *v);
        let truncated = newer.len() > limit;
        newer.truncate(limit);
        let to = if truncated { newer.last().unwrap().0 } else { s.version };
        let nodes: Vec<Value> = if s.silent && !upload.nodes.is_empty() { vec![] } else { newer.into_iter().map(|(_, n)| n).collect() };
        Ok(json!({"toVersion": to.to_string(), "truncated": truncated, "nodes": nodes, "userInfo": {"labels": s.labels}}))
    }
}
