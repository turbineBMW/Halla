//! Order and nesting of list items.
use halla_core::Store;

fn shown(s: &Store, list: &str) -> Vec<String> {
    s.note(list).unwrap().items.iter().map(|i| format!("{}{}", if i.parent.is_some() { "-" } else { "" }, i.text)).collect()
}
fn id(s: &Store, list: &str, text: &str) -> String { s.note(list).unwrap().items.iter().find(|i| i.text == text).unwrap().id.clone() }

#[test]
fn items_are_inserted_below() {
    let mut s = Store::in_memory().unwrap();
    let l = s.create_list("L", &["a", "b"]).unwrap();
    let a = id(&s, &l, "a");
    // Enough to use up the room between two neighbours several times.
    for i in 0..40 { s.insert_item(&l, &a, &i.to_string()).unwrap(); }
    let mut want: Vec<String> = (0..40).rev().map(|i| i.to_string()).collect();
    want.insert(0, "a".into());
    want.push("b".into());
    assert_eq!(shown(&s, &l), want);
}

#[test]
fn a_new_item_joins_the_level_it_is_added_at() {
    let mut s = Store::in_memory().unwrap();
    let l = s.create_list("L", &["a", "b"]).unwrap();
    let a = id(&s, &l, "a");
    let x = s.add_item(&l, "x", Some(&a)).unwrap();
    s.insert_item(&l, &a, "first").unwrap();
    s.insert_item(&l, &x, "last").unwrap();
    assert_eq!(shown(&s, &l), ["a", "-first", "-x", "-last", "b"]);
    s.delete_item(&l, &a).unwrap();
    assert_eq!(s.note(&l).unwrap().items.len(), 4, "sub-items outlive their parent");
}

#[test]
fn items_move_with_what_is_under_them() {
    let mut s = Store::in_memory().unwrap();
    let l = s.create_list("L", &["a", "b", "c"]).unwrap();
    let (a, b, c) = (id(&s, &l, "a"), id(&s, &l, "b"), id(&s, &l, "c"));
    let x = s.add_item(&l, "x", Some(&a)).unwrap();
    s.move_item(&l, &c, &a).unwrap();
    assert_eq!(shown(&s, &l), ["c", "a", "-x", "b"]);
    s.move_item(&l, &a, &c).unwrap();
    assert_eq!(shown(&s, &l), ["a", "-x", "c", "b"]);
    s.move_item(&l, &b, &x).unwrap();
    assert_eq!(shown(&s, &l), ["a", "-b", "-x", "c"]);
    s.move_item(&l, &a, &x).unwrap(); // into itself: nothing happens
    s.move_item(&l, &x, &c).unwrap();
    assert_eq!(shown(&s, &l), ["a", "-b", "x", "c"]);
}

#[test]
fn new_notes_come_first() {
    let mut s = Store::in_memory().unwrap();
    for t in ["1", "2", "3"] { s.create_note(t, "").unwrap(); }
    assert_eq!(s.notes().unwrap().iter().map(|n| n.title.clone()).collect::<Vec<_>>(), ["3", "2", "1"]);
}

#[test]
fn indenting_goes_below_what_is_there_and_back_out_right_after() {
    let mut s = Store::in_memory().unwrap();
    let l = s.create_list("L", &["a", "b", "c"]).unwrap();
    let (a, b) = (id(&s, &l, "a"), id(&s, &l, "b"));
    // Added later, so they sort below everything.
    let x = s.add_item(&l, "x", Some(&a)).unwrap();
    s.add_item(&l, "y", Some(&a)).unwrap();
    s.set_item_parent(&l, &b, Some(&a)).unwrap();
    assert_eq!(shown(&s, &l), ["a", "-x", "-y", "-b", "c"]);
    s.set_item_parent(&l, &x, None).unwrap();
    assert_eq!(shown(&s, &l), ["a", "-y", "-b", "x", "c"]);
    // What was under a deleted item stays where it was.
    s.delete_item(&l, &a).unwrap();
    assert_eq!(shown(&s, &l), ["y", "b", "x", "c"]);
}

#[test]
fn two_labels_never_share_a_name() {
    let mut s = Store::in_memory().unwrap();
    s.create_label("Home").unwrap();
    let work = s.create_label("Work").unwrap();
    assert!(matches!(s.rename_label(&work, "home"), Err(halla_core::Error::LabelExists)));
    s.rename_label(&work, "WORK").unwrap();
    assert_eq!(s.labels().unwrap().iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["Home", "WORK"]);
}
