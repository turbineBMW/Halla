//! Helpers for the raw JSON nodes. Halla never converts a node to a struct and back: it keeps
//! what the server sent and lays edits over it, so fields it doesn't know survive.
use jiff::Timestamp;
use serde_json::{Map, Value, json};

/// "Not set", for the trashed and deleted times.
pub const EPOCH: &str = "1970-01-01T00:00:00.000Z";

pub fn now() -> String {
    Timestamp::now().strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

pub fn node_id() -> String {
    format!("{:x}.{:016x}", Timestamp::now().as_millisecond(), rand::random::<u64>())
}

pub fn label_id() -> String {
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let name: String = (0..12).map(|_| CHARS[rand::random_range(0..CHARS.len())] as char).collect();
    format!("tag.{name}.{:x}", Timestamp::now().as_millisecond())
}

pub fn str<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

/// Whether a time is present and not the epoch, which the server writes in several forms.
pub fn time_set(v: &Value) -> bool {
    v.as_str().is_some_and(|s| !s.is_empty() && !s.starts_with("1970-01-01T00:00:00"))
}

pub fn deleted(node: &Value) -> bool {
    time_set(&node["timestamps"]["deleted"])
}

/// Sort values are 64-bit integers written as strings; higher comes first.
pub fn sort(node: &Value) -> i64 {
    let v = &node["sortValue"];
    v.as_i64().or_else(|| v.as_str()?.parse().ok()).unwrap_or(0)
}

/// Lay `patch` over `base`. Objects merge, `null` removes a key, other values replace. Label and
/// share lists merge per entry, so labelling a note here keeps a label added elsewhere.
pub fn merge(base: &mut Value, patch: &Value) {
    let Some(patch) = patch.as_object() else {
        *base = patch.clone();
        return;
    };
    if !base.is_object() {
        *base = Value::Object(Map::new());
    }
    let base = base.as_object_mut().expect("just made an object");
    for (key, value) in patch {
        let identity = match key.as_str() {
            "labelIds" => Some("labelId"),
            "shareRequests" => Some("email"),
            _ => None,
        };
        if value.is_null() {
            base.remove(key);
        } else if let (Some(identity), Some(new)) = (identity, value.as_array()) {
            let list = base.entry(key.clone()).or_insert_with(|| json!([]));
            let mut merged = list.as_array().cloned().unwrap_or_default();
            merged.retain(|old| !new.iter().any(|n| n[identity] == old[identity]));
            merged.extend(new.iter().cloned());
            *list = Value::Array(merged);
        } else if value.is_object() {
            merge(base.entry(key.clone()).or_insert_with(|| json!({})), value);
        } else {
            base.insert(key.clone(), value.clone());
        }
    }
}

/// A new node as the Android app would create it.
pub fn new_node(kind: &str, parent: &str) -> Value {
    let now = now();
    json!({
        "kind": "notes#node",
        "id": node_id(),
        "type": kind,
        "parentId": parent,
        "sortValue": rand::random_range(1_000_000_000i64..10_000_000_000).to_string(),
        "text": "",
        "timestamps": {"kind": "notes#timestamps", "created": now, "updated": now, "userEdited": now},
        "nodeSettings": {
            "newListItemPlacement": "BOTTOM",
            "graveyardState": "COLLAPSED",
            "checkedListItemsPolicy": "GRAVEYARD",
        },
        "annotationsGroup": {"kind": "notes#annotationsGroup"},
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merging_keeps_unknown_fields_and_other_labels() {
        let mut node = json!({"title": "a", "mystery": {"x": 1}, "timestamps": {"created": "c", "updated": "u"},
            "labelIds": [{"labelId": "one"}, {"labelId": "two"}]});
        merge(&mut node, &json!({"title": "b", "timestamps": {"updated": "v"},
            "labelIds": [{"labelId": "two", "deleted": "now"}, {"labelId": "three"}]}));
        assert_eq!(node, json!({"title": "b", "mystery": {"x": 1}, "timestamps": {"created": "c", "updated": "v"},
            "labelIds": [{"labelId": "one"}, {"labelId": "two", "deleted": "now"}, {"labelId": "three"}]}));
    }

    #[test]
    fn epoch_in_any_form_means_unset() {
        assert!(!time_set(&json!(EPOCH)));
        assert!(!time_set(&json!("1970-01-01T00:00:00")));
        assert!(!time_set(&Value::Null));
        assert!(time_set(&json!(now())));
        assert_eq!(now().len(), EPOCH.len());
    }
}
