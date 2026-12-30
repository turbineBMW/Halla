//! Read-only view of a note for the interface, built from its raw nodes.
use crate::wire;
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteKind { Text, List }

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub id: String,
    pub text: String,
    pub checked: bool,
    /// The item this one is indented under.
    pub parent: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Media {
    pub id: String,
    pub server_id: Option<String>,
    /// `IMAGE`, `DRAWING` or `AUDIO`.
    pub kind: String,
    pub mime: String,
    pub drawing_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Label { pub id: String, pub name: String }

#[derive(Clone, Debug, PartialEq)]
pub struct Note {
    pub id: String,
    pub server_id: Option<String>,
    pub kind: NoteKind,
    pub title: String,
    /// The body of a text note; empty for a list.
    pub text: String,
    /// Attributes of each character of `text` and of its end (see `format`); empty if all plain.
    pub format: Vec<u8>,
    /// List items in display order, each indented one after its parent.
    pub items: Vec<Item>,
    /// Keep's name for the colour (`DEFAULT`, `RED`, `CERULEAN`, …).
    pub color: String,
    pub pinned: bool,
    pub archived: bool,
    pub trashed: bool,
    pub labels: Vec<Label>,
    pub collaborators: Vec<String>,
    pub media: Vec<Media>,
    pub edited: String,
    /// Has changes that haven't reached Google.
    pub pending: bool,
}

fn opt(v: &Value, key: &str) -> Option<String> {
    v[key].as_str().filter(|s| !s.is_empty()).map(str::to_owned)
}

impl Note {
    /// `children` are the live nodes whose parent is `node`.
    pub(crate) fn from_nodes(node: &Value, mut children: Vec<Value>, labels: &[Label], pending: bool) -> Option<Self> {
        let kind = match wire::str(node, "type") { "NOTE" => NoteKind::Text, "LIST" => NoteKind::List, _ => return None };
        // The ID breaks ties, so the order never flickers.
        children.sort_by(|a, b| wire::sort(b).cmp(&wire::sort(a)).then_with(|| wire::str(a, "id").cmp(wire::str(b, "id"))));
        let (lines, blobs): (Vec<_>, Vec<_>) = children.into_iter().partition(|c| c["type"] == "LIST_ITEM");
        let exists = |id: &str| lines.iter().any(|l| wire::str(l, "id") == id && opt(l, "superListItemId").is_none());
        let all: Vec<Item> = lines.iter().map(|l| Item {
            id: wire::str(l, "id").into(),
            text: wire::str(l, "text").into(),
            checked: l["checked"].as_bool().unwrap_or(false),
            // An item whose parent is gone is shown as a top-level one rather than lost.
            parent: opt(l, "superListItemId").filter(|p| exists(p)),
        }).collect();
        let mut items = Vec::with_capacity(all.len());
        for top in all.iter().filter(|i| i.parent.is_none()) {
            items.push(top.clone());
            items.extend(all.iter().filter(|i| i.parent.as_ref() == Some(&top.id)).cloned());
        }
        let text = match (kind, items.first()) {
            (NoteKind::Text, Some(_)) => items.iter().map(|i| i.text.as_str()).collect::<Vec<_>>().join("\n"),
            (NoteKind::Text, None) => wire::str(node, "text").into(),
            (NoteKind::List, _) => String::new(),
        };
        if kind == NoteKind::Text { items.clear(); }
        let has_label = |id: &str| node["labelIds"].as_array().is_some_and(|l| l.iter().any(|l| l["labelId"] == id && !wire::time_set(&l["deleted"])));
        let times = &node["timestamps"];
        Some(Self {
            id: wire::str(node, "id").into(),
            server_id: opt(node, "serverId"),
            kind, text, items,
            format: Vec::new(),
            title: wire::str(node, "title").into(),
            color: opt(node, "color").unwrap_or_else(|| "DEFAULT".into()),
            pinned: node["isPinned"].as_bool().unwrap_or(false),
            archived: node["isArchived"].as_bool().unwrap_or(false),
            trashed: wire::time_set(&times["trashed"]),
            labels: labels.iter().filter(|l| has_label(&l.id)).cloned().collect(),
            collaborators: node["roleInfo"].as_array().into_iter().flatten().filter_map(|r| opt(r, "email")).collect(),
            media: blobs.iter().filter(|b| b["type"] == "BLOB").map(|b| Media {
                id: wire::str(b, "id").into(),
                server_id: opt(b, "serverId"),
                kind: wire::str(&b["blob"], "type").into(),
                mime: wire::str(&b["blob"], "mimetype").into(),
                drawing_id: opt(&b["blob"]["drawingInfo"], "drawingId"),
            }).collect(),
            edited: opt(times, "userEdited").or_else(|| opt(times, "updated")).unwrap_or_default(),
            pending,
        })
    }
}
