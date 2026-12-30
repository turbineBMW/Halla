//! Syncing against recorded (anonymised) answers and a small stand-in for the server.
use halla_core::{Error, NoteKind, Result, Store, client::{Remote, Upload}, fake::Fake, sync};
use serde_json::{Value, json};
use std::{collections::VecDeque, sync::Mutex};

struct Recorded(Mutex<VecDeque<Value>>);
impl Remote for Recorded {
    async fn changes(&self, u: Upload) -> Result<Value> {
        if u.documents { return Ok(json!({"toVersion": "1"})); }
        self.0.lock().unwrap().pop_front().ok_or(Error::Protocol("no more recordings"))
    }
}

fn store() -> Mutex<Store> { Mutex::new(Store::in_memory().unwrap()) }

#[tokio::test]
async fn reads_recorded_accounts() {
    let page = |s: &str| serde_json::from_str::<Value>(s).unwrap();
    let remote = Recorded(Mutex::new([page(include_str!("data/keep-00")), page(include_str!("data/keep-01")), page(include_str!("data/keep-02"))].into()));
    let db = store();
    sync(&remote, &db).await.unwrap();
    {
        let s = db.lock().unwrap();
        let notes = s.notes().unwrap();
        // One has a deleted time of 1970, which means it isn't deleted.
        assert_eq!(notes.len(), 39);
        assert_eq!(notes.iter().filter(|n| n.kind == NoteKind::List).count(), 11);
        assert_eq!(s.labels().unwrap().iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["xxx", "yyy", "zzz"]);
        assert_eq!(notes.iter().map(|n| n.labels.len()).max(), Some(2));
        assert_eq!(notes.iter().map(|n| n.collaborators.len()).max(), Some(2));
        assert!(notes.iter().any(|n| n.media.iter().any(|m| m.drawing_id.is_some())));
        assert!(notes.iter().all(|n| !n.pending));
    }
    sync(&remote, &db).await.unwrap();
    assert!(db.lock().unwrap().notes().unwrap().iter().any(|n| n.text == "Wow"));
    sync(&remote, &db).await.unwrap();
    assert!(db.lock().unwrap().notes().unwrap().iter().any(|n| n.title == "Test"));
}

#[tokio::test]
async fn every_edit_reaches_a_second_device() {
    for silent in [false, true] {
        let (remote, a, b) = (Fake::default(), store(), store());
        remote.state.lock().unwrap().silent = silent;
        let (note, list, milk, soy, label);
        {
            let mut s = a.lock().unwrap();
            note = s.create_note("Title", "Body").unwrap();
            list = s.create_list("Shop", &["Milk", "Bread"]).unwrap();
            milk = s.note(&list).unwrap().items[0].id.clone();
            soy = s.add_item(&list, "Soy", Some(&milk)).unwrap();
            label = s.create_label("Home").unwrap();
            s.set_label(&note, &label, true).unwrap();
        }
        sync(&remote, &a).await.unwrap();
        assert_eq!(a.lock().unwrap().pending_count().unwrap(), 0);
        {
            let mut s = a.lock().unwrap();
            s.set_text(&note, "New body").unwrap();
            s.set_color(&note, "TEAL").unwrap();
            s.set_pinned(&note, true).unwrap();
            s.set_checked(&list, &milk, true).unwrap();
        }
        sync(&remote, &a).await.unwrap();
        sync(&remote, &b).await.unwrap();
        {
            let s = b.lock().unwrap();
            let n = s.note(&note).unwrap();
            assert_eq!((n.title.as_str(), n.text.as_str(), n.color.as_str(), n.pinned, n.labels[0].name.as_str()), ("Title", "New body", "TEAL", true, "Home"));
            let l = s.note(&list).unwrap();
            assert_eq!(l.items.iter().map(|i| (i.text.as_str(), i.checked)).collect::<Vec<_>>(), [("Milk", true), ("Soy", true), ("Bread", false)]);
            assert_eq!(l.items[1].parent.as_deref(), Some(milk.as_str()));
        }
        {
            let mut s = a.lock().unwrap();
            s.set_checked(&list, &soy, false).unwrap();
            assert!(!s.note(&list).unwrap().items[0].checked, "the parent is unchecked too");
            s.delete_label(&label).unwrap();
            s.set_trashed(&list, true).unwrap();
            s.delete_note(&note).unwrap();
        }
        sync(&remote, &a).await.unwrap();
        assert_eq!(a.lock().unwrap().notes().unwrap().len(), 1);
        sync(&remote, &b).await.unwrap();
        let s = b.lock().unwrap();
        assert!(matches!(s.note(&note), Err(Error::NotFound(_))));
        assert!(s.note(&list).unwrap().trashed && s.labels().unwrap().is_empty());
    }
}

#[tokio::test]
async fn unknown_fields_and_remote_edits_survive_a_local_edit() {
    let (remote, db) = (Fake::default(), store());
    let id = db.lock().unwrap().create_note("Title", "Body").unwrap();
    sync(&remote, &db).await.unwrap();
    remote.edit(&id, |n| n["futureFormatting"] = json!([{"bold": [0, 4]}]));
    sync(&remote, &db).await.unwrap();
    // Meanwhile another device renames the note; here only the colour changes.
    remote.edit(&id, |n| n["title"] = json!("Renamed"));
    db.lock().unwrap().set_color(&id, "RED").unwrap();
    let report = sync(&remote, &db).await.unwrap();
    let n = remote.get(&id);
    assert_eq!((n["title"].as_str(), n["color"].as_str(), report.conflicts), (Some("Renamed"), Some("RED"), 0));
    assert_eq!(n["futureFormatting"], json!([{"bold": [0, 4]}]));
    // Text that wasn't edited is not sent, so it can't undo someone else's.
    let list = db.lock().unwrap().create_list("L", &["a"]).unwrap();
    sync(&remote, &db).await.unwrap();
    let line = remote.line(&list)["id"].as_str().unwrap().to_owned();
    db.lock().unwrap().set_checked(&list, &line, true).unwrap();
    sync(&remote, &db).await.unwrap();
    let uploads = &remote.state.lock().unwrap().uploads;
    let sent = uploads.last().unwrap().nodes.iter().find(|n| n["id"] == line.as_str()).unwrap();
    assert!(sent.get("text").is_none());
}

#[tokio::test]
async fn text_changed_on_both_sides_keeps_both() {
    let (remote, db) = (Fake::default(), store());
    let id = db.lock().unwrap().create_note("Title", "Body").unwrap();
    sync(&remote, &db).await.unwrap();
    let line = remote.line(&id)["id"].as_str().unwrap().to_owned();
    remote.edit(&line, |n| n["text"] = json!("Theirs"));
    db.lock().unwrap().set_text(&id, "Ours").unwrap();
    assert_eq!(sync(&remote, &db).await.unwrap().conflicts, 1);
    assert_eq!(remote.get(&line)["text"], "Ours");
    assert_eq!(db.lock().unwrap().conflict_count().unwrap(), 1);
}

#[tokio::test]
async fn an_edit_made_while_uploading_stays_pending() {
    let db = store();
    let mut s = db.into_inner().unwrap();
    let id = s.create_note("One", "x").unwrap();
    let sent = s.pending().unwrap();
    s.set_title(&id, "Two").unwrap();
    let echo: Vec<Value> = sent.nodes.iter().map(|n| n.json.clone()).collect();
    s.apply(&json!({"toVersion": "1", "nodes": echo}), &sent).unwrap();
    assert_eq!((s.note(&id).unwrap().title.as_str(), s.pending_count().unwrap(), s.conflict_count().unwrap()), ("Two", 1, 0));
}

#[tokio::test]
async fn a_full_download_drops_what_is_gone_but_not_local_work() {
    let (remote, db) = (Fake::default(), store());
    let (gone, kept) = { let mut s = db.lock().unwrap(); (s.create_note("Gone", "").unwrap(), s.create_note("Kept", "").unwrap()) };
    sync(&remote, &db).await.unwrap();
    let new = db.lock().unwrap().create_note("Offline", "").unwrap();
    {
        let mut s = remote.state.lock().unwrap();
        s.nodes.retain(|(_, n)| n["id"] != gone.as_str() && n["parentId"] != gone.as_str());
        s.force_resync = true;
        s.page = 1; // and in several pages
    }
    assert!(sync(&remote, &db).await.unwrap().full);
    let s = db.lock().unwrap();
    assert!(s.note(&gone).is_err());
    s.note(&kept).unwrap();
    s.note(&new).unwrap();
    assert_eq!(s.pending_count().unwrap(), 0);
    assert_eq!(remote.get(&new)["title"], "Offline");
}
