//! `halla demo`: made-up notes and a stand-in for Google, for trying or testing the interface
//! without an account. Nothing is stored or sent.
use halla_core::{Store, fake::Fake, format::{BOLD, ITALIC, UNDERLINE, heading_attr}};

pub fn account() -> (Fake, Store) {
    let mut s = Store::in_memory().expect("a database in memory");
    fill(&mut s).expect("demo notes");
    (Fake::default(), s)
}

fn fill(s: &mut Store) -> halla_core::Result<()> {
    let (home, ideas, travel) = (s.create_label("Home")?, s.create_label("Ideas")?, s.create_label("Travel")?);
    let long = s.create_list("Everything I might pack", &[])?;
    for i in 1..=500 { s.add_item(&long, &format!("Thing number {i}{}", if i % 25 == 0 { ", which has a much longer description so that it has to wrap onto a second line in the editor" } else { "" }), None)?; }
    let n = s.create_note("Old plan", "This one is archived.")?;
    s.set_archived(&n, true)?;
    let n = s.create_note("Thrown away", "This one is in the trash.")?;
    s.set_trashed(&n, true)?;
    let n = s.create_note("", "A note without a title. Räksmörgås, 日本語 and 🦐 should all look right.")?;
    s.set_color(&n, "YELLOW")?;
    let n = s.create_note("Cabin weekend", "Leave Friday after lunch.\n\nBring the good coffee, the board games and warm socks. The road past the lake is closed, so take the northern route.\n\nhttps://example.com/map")?;
    s.set_color(&n, "TEAL")?;
    s.set_label(&n, &travel, true)?;
    let n = s.create_note("Name ideas", "Hålla — to keep, to hold")?;
    s.set_color(&n, "PURPLE")?;
    s.set_label(&n, &ideas, true)?;
    for (i, color) in ["RED", "ORANGE", "GREEN", "BLUE", "CERULEAN", "PINK", "BROWN", "GRAY"].iter().enumerate() {
        let n = s.create_note(&format!("Colour {}", i + 1), &"Some words to give each card a different height. ".repeat(i % 4 + 1))?;
        s.set_color(&n, color)?;
    }
    // Text with its formatting: attributes, and the heading level of a line that ends there.
    let parts = [("Waffles", 0, 1), ("Makes about ten, enough for ", 0, 0), ("four hungry people", BOLD, 0), (".", 0, 0), ("", 0, 9), ("Batter", 0, 2), ("Whisk ", 0, 0), ("gently", ITALIC, 0), (" and let it rest for ", 0, 0), ("30 minutes", UNDERLINE, 0), (".", 0, 9), ("Butter the iron ", 0, 0), ("every", BOLD | ITALIC, 0), (" time.", 0, 0)];
    let (mut text, mut attrs) = (String::new(), Vec::new());
    for (t, attr, end) in parts {
        text.push_str(t);
        attrs.extend(t.chars().map(|_| attr));
        if end > 0 { text.push('\n'); attrs.push(if end == 9 { 0 } else { heading_attr(end) }); }
    }
    let n = s.create_note("Sunday recipe", "")?;
    s.set_body(&n, &text, &attrs)?;
    let shop = s.create_list("Groceries", &["Milk", "Bread", "Cheese", "Coffee"])?;
    let items = s.note(&shop)?.items;
    s.add_item(&shop, "Oat", Some(&items[0].id))?;
    s.add_item(&shop, "Whole", Some(&items[0].id))?;
    s.set_checked(&shop, &items[3].id, true)?;
    s.set_label(&shop, &home, true)?;
    s.set_pinned(&shop, true)?;
    let n = s.create_note("Wi-Fi for guests", "Network: Halla\nAsk us for the password")?;
    s.set_label(&n, &home, true)?;
    s.set_pinned(&n, true)
}
