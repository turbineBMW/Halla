//! Formatting between two devices and the stand-in server.
use halla_core::{Store, fake::Fake, format::{BOLD, ITALIC, Rich, heading_attr}, sync};
use std::sync::Mutex;

struct Two { remote: Fake, a: Mutex<Store>, b: Mutex<Store>, note: String }

/// Attributes from a picture: a letter per character and one for the end.
fn attrs(s: &str) -> Vec<u8> { s.chars().map(|c| match c { 'b' => BOLD, 'i' => ITALIC, 'x' => BOLD | ITALIC, '1' => heading_attr(1), '2' => heading_attr(2), _ => 0 }).collect() }

impl Two {
    async fn new(text: &str, format: &str) -> Self {
        let t = Self { remote: Fake::default(), a: Mutex::new(Store::in_memory().unwrap()), b: Mutex::new(Store::in_memory().unwrap()), note: String::new() };
        let note = { let mut s = t.a.lock().unwrap(); let n = s.create_note("T", "").unwrap(); s.set_body(&n, text, &attrs(format)).unwrap(); n };
        let t = Self { note, ..t };
        t.sync().await;
        t
    }
    async fn sync(&self) { for s in [&self.a, &self.b] { sync(&self.remote, s).await.unwrap(); } }
    fn edit(&self, s: &Mutex<Store>, text: &str, format: &str) { s.lock().unwrap().set_body(&self.note, text, &attrs(format)).unwrap(); }
    /// Both devices and the server show this, and nothing is waiting.
    #[track_caller]
    fn all(&self, text: &str, format: &str) {
        let want = Rich::new(text, &attrs(format)).visible();
        for s in [&self.a, &self.b] {
            let s = s.lock().unwrap();
            let n = s.note(&self.note).unwrap();
            assert_eq!((n.text.as_str(), &n.format, n.pending), (text, &want, false));
            assert_eq!(s.notes().unwrap()[0], n);
            assert_eq!(s.pending_count().unwrap(), 0);
        }
        assert_eq!(self.remote.state.lock().unwrap().documents[&self.note].doc.rich.visible(), want);
    }
}

#[tokio::test]
async fn formatting_reaches_another_device_and_can_be_removed() {
    let t = Two::new("Big\n🦐 word", "   1  bbbb ").await;
    t.all("Big\n🦐 word", "   1  bbbb ");
    t.edit(&t.b, "Big\n🦐 word", "   2  bbii ");
    t.sync().await; t.sync().await;
    t.all("Big\n🦐 word", "   2  bbii ");
    t.edit(&t.a, "Big\n🦐 word", "");
    assert!(t.a.lock().unwrap().note(&t.note).unwrap().format.is_empty(), "shown at once");
    t.sync().await;
    t.all("Big\n🦐 word", "           ");
}

/// Google puts the new line break before the old one, which would hand the heading to the new line.
#[tokio::test]
async fn a_line_added_below_a_heading_leaves_it_one() {
    let t = Two::new("Big\nrest", "   1     ").await;
    t.edit(&t.a, "Big\nnew\nrest", "   1         ");
    t.sync().await;
    t.all("Big\nnew\nrest", "   1         ");
}

#[tokio::test]
async fn plain_edits_keep_formatting_and_cost_no_extra_upload() {
    let t = Two::new("a bold z", "  bbbb   ").await;
    let before = t.remote.state.lock().unwrap().document_uploads;
    t.a.lock().unwrap().set_text(&t.note, "a boXld z").unwrap();
    t.sync().await;
    t.all("a boXld z", "  bbbbb   ");
    assert_eq!(t.remote.state.lock().unwrap().document_uploads, before);
}

#[tokio::test]
async fn formatting_from_both_sides_is_combined() {
    let t = Two::new("one two", "").await;
    t.edit(&t.a, "one two", "bbb     ");
    t.remote.format(&t.note, &attrs("    iii "));
    t.sync().await;
    t.all("one two", "bbb iii ");
    // Even when the text changed too.
    t.edit(&t.b, "one two!", "bbb  iiix");
    t.remote.format(&t.note, &attrs("xbb iii "));
    t.sync().await; t.sync().await;
    assert_eq!(t.remote.state.lock().unwrap().documents[&t.note].doc.rich.visible(), Rich::new("one two!", &attrs("xbb  iii ")).visible());
}

#[tokio::test]
async fn refused_formatting_is_tried_again_and_never_holds_up_text() {
    let t = Two::new("one two", "").await;
    t.remote.state.lock().unwrap().refuse = 1;
    t.edit(&t.a, "one two", "bbb     ");
    t.sync().await;
    t.all("one two", "bbb     ");
    t.remote.state.lock().unwrap().refuse = 99;
    t.edit(&t.a, "one two three", "iii          ");
    t.sync().await;
    assert_eq!(t.b.lock().unwrap().note(&t.note).unwrap().text, "one two three");
    assert_eq!(t.a.lock().unwrap().pending_count().unwrap(), 0, "given up");
}

#[tokio::test]
async fn an_unknown_change_leads_to_a_fresh_download() {
    let t = Two::new("one two", "bbb     ").await;
    t.a.lock().unwrap().apply_formats(&serde_json::json!({"toVersion": "1"}), false).unwrap();
    let odd = serde_json::json!({"toVersion": "9", "nodes": [{"id": t.note, "parentId": "root", "type": "NOTE", "serverChanges": {"changes": [{"revision": "99", "serializedCommand": "[\"new\"]"}]}}]});
    assert_eq!(t.a.lock().unwrap().apply_formats(&odd, false).unwrap(), None);
    t.remote.format(&t.note, &attrs("iii     "));
    t.sync().await;
    t.all("one two", "iii     ");
}

#[tokio::test]
async fn formatting_of_a_deleted_note_does_not_wait_forever() {
    for silent in [false, true] {
        let t = Two::new("word", "     ").await;
        t.remote.state.lock().unwrap().silent = silent;
        t.edit(&t.a, "word", "bbbb ");
        t.a.lock().unwrap().delete_note(&t.note).unwrap();
        sync(&t.remote, &t.a).await.unwrap();
        assert_eq!(t.a.lock().unwrap().pending_count().unwrap(), 0);
    }
}
