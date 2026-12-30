//! One note in the grid.
use super::Context;
use adw::prelude::*;
use gtk4::{gdk, gio, glib, pango};
use halla_core::{Note, NoteKind};
use std::rc::Rc;

const MAX_ITEMS: usize = 8;
const MAX_CHARS: usize = 600;

pub const COLORS: [(&str, &str); 12] = [
    ("DEFAULT", "Default"), ("RED", "Coral"), ("ORANGE", "Peach"), ("YELLOW", "Sand"), ("GREEN", "Mint"), ("TEAL", "Sage"),
    ("BLUE", "Fog"), ("CERULEAN", "Storm"), ("PURPLE", "Dusk"), ("PINK", "Blossom"), ("BROWN", "Clay"), ("GRAY", "Chalk"),
];

/// Give `w` the note's colour, replacing any it had.
pub fn tint(w: &impl IsA<gtk4::Widget>, color: &str) {
    w.add_css_class("halla-tint");
    for (c, _) in COLORS { w.remove_css_class(&format!("halla-{c}")); }
    w.remove_css_class("halla-colored");
    // A colour Keep adds later shows as the default one, and is left as it is on the note.
    if COLORS.iter().any(|(c, _)| *c == color) {
        w.add_css_class(&format!("halla-{color}"));
        if color != "DEFAULT" { w.add_css_class("halla-colored"); }
    }
}

fn label(text: &str, lines: i32) -> gtk4::Label {
    gtk4::Label::builder().label(text).xalign(0.0).wrap(true).wrap_mode(pango::WrapMode::WordChar).ellipsize(pango::EllipsizeMode::End).lines(lines).build()
}

pub fn card(ctx: &Rc<Context>, note: &Note) -> gtk4::Button {
    let content = gtk4::Box::builder().orientation(gtk4::Orientation::Vertical).spacing(8).margin_top(12).margin_bottom(12).margin_start(14).margin_end(14).build();
    if !note.title.is_empty() {
        let l = label(&note.title, 3);
        l.add_css_class("halla-card-title");
        content.append(&l);
    }
    match note.kind {
        NoteKind::Text if !note.text.trim().is_empty() => {
            let text: String = note.text.chars().take(MAX_CHARS).collect();
            let l = label(&text, 12);
            l.set_attributes(Some(&super::rich::attributes(&text, &note.format)));
            content.append(&l);
        }
        NoteKind::Text => {}
        NoteKind::List => {
            let open: Vec<_> = note.items.iter().filter(|i| !i.checked).collect();
            for i in open.iter().take(MAX_ITEMS) {
                let row = gtk4::Box::builder().spacing(8).margin_start(if i.parent.is_some() { 18 } else { 0 }).build();
                row.append(&gtk4::Image::builder().icon_name("checkbox-symbolic").valign(gtk4::Align::Start).margin_top(2).css_classes(["dim-label"]).build());
                row.append(&label(&i.text.chars().take(200).collect::<String>(), 2));
                content.append(&row);
            }
            let (more, done) = (open.len().saturating_sub(MAX_ITEMS), note.items.len() - open.len());
            let rest: Vec<String> = [(more, "more"), (done, "done")].into_iter().filter(|(n, _)| *n > 0).map(|(n, what)| format!("{n} {what}")).collect();
            if !rest.is_empty() {
                let l = label(&rest.join(" · "), 1);
                l.add_css_class("dim-label");
                l.add_css_class("caption");
                content.append(&l);
            }
        }
    }
    if !note.labels.is_empty() || note.collaborators.len() > 1 {
        let chips = adw::WrapBox::builder().child_spacing(6).line_spacing(6).build();
        for l in &note.labels {
            chips.append(&gtk4::Label::builder().label(&l.name).ellipsize(pango::EllipsizeMode::End).max_width_chars(20).css_classes(["halla-chip"]).build());
        }
        if note.collaborators.len() > 1 {
            chips.append(&gtk4::Image::builder().icon_name("system-users-symbolic").tooltip_text(note.collaborators.join("\n")).css_classes(["dim-label"]).build());
        }
        content.append(&chips);
    }
    if content.first_child().is_none() && note.media.is_empty() {
        let l = label("Empty note", 1);
        l.add_css_class("dim-label");
        content.append(&l);
    }

    let all = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    if let Some(m) = note.media.iter().find(|m| m.kind != "AUDIO") { all.append(&picture(ctx, note, m, 260)); }
    if note.media.iter().any(|m| m.kind == "AUDIO") { content.append(&gtk4::Image::builder().icon_name("audio-x-generic-symbolic").halign(gtk4::Align::Start).tooltip_text("Has a recording").build()); }
    if content.first_child().is_some() { all.append(&content); }

    let name = if note.title.is_empty() { note.text.lines().next().or(note.items.first().map(|i| i.text.as_str())).unwrap_or("Empty note") } else { &note.title };
    let button = gtk4::Button::builder().child(&all).css_classes(["halla-card"]).overflow(gtk4::Overflow::Hidden).build();
    button.update_property(&[gtk4::accessible::Property::Label(name)]);
    tint(&button, &note.color);
    let id = note.id.clone();
    button.connect_clicked(glib::clone!(#[weak] ctx, #[strong] id, move |_| super::editor::open(&ctx, &id)));
    let secondary = gtk4::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
    secondary.connect_pressed(glib::clone!(#[weak] ctx, #[weak] button, #[strong] note, move |_, _, x, y| menu(&ctx, &button, &note, x, y)));
    button.add_controller(secondary);
    button
}

/// An attachment that fills in once loaded.
pub fn picture(ctx: &Rc<Context>, note: &Note, media: &halla_core::Media, height: i32) -> gtk4::Widget {
    let pic = gtk4::Picture::builder().content_fit(gtk4::ContentFit::Cover).can_shrink(true).height_request(120).alternative_text("Attachment").build();
    if let Some(load) = ctx.engine.media(note, media) {
        glib::spawn_future_local(glib::clone!(#[weak] pic, async move {
            let bytes = match crate::rt::run(load).await { Ok(b) => b, Err(e) => { tracing::warn!("attachment: {e}"); return; } };
            match gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)) {
                Ok(t) => {
                    // As tall as the picture would be in a card, within reason.
                    pic.set_height_request((230 * t.height() / t.width().max(1)).clamp(80, height));
                    pic.set_paintable(Some(&t));
                }
                Err(e) => tracing::warn!("attachment: {e}"),
            }
        }));
    }
    pic.upcast()
}

type Act = Box<dyn Fn(&Rc<Context>)>;

pub fn menu(ctx: &Rc<Context>, at: &gtk4::Button, note: &Note, x: f64, y: f64) {
    let group = gio::SimpleActionGroup::new();
    let menu = gio::Menu::new();
    let add = |name: &str, label: &str, f: Act| {
        let action = gio::SimpleAction::new(name, None);
        action.connect_activate(glib::clone!(#[weak] ctx, move |_, _| f(&ctx)));
        group.add_action(&action);
        menu.append(Some(label), Some(&format!("card.{name}")));
    };
    let (id, pinned, archived) = (note.id.clone(), note.pinned, note.archived);
    if note.trashed {
        let n = id.clone();
        add("restore", "Restore", Box::new(move |c| c.restore(&n)));
        add("delete", "Delete Forever…", Box::new(move |c| c.delete_forever(&id)));
    } else {
        let n = id.clone();
        add("pin", if pinned { "Unpin" } else { "Pin" }, Box::new(move |c| { c.edit(|s| s.set_pinned(&n, !pinned)); }));
        let n = id.clone();
        add("archive", if archived { "Unarchive" } else { "Archive" }, Box::new(move |c| c.archive(&n, !archived)));
        add("trash", "Move to Trash", Box::new(move |c| c.trash(&id)));
    }
    at.insert_action_group("card", Some(&group));
    let popover = gtk4::PopoverMenu::from_model(Some(&menu));
    popover.set_parent(at);
    popover.set_has_arrow(false);
    popover.set_halign(gtk4::Align::Start);
    popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
    // Off the screen when closed, or when the card goes away under it. It's removed only after the
    // chosen action has run, and the card has to outlive it: GTK leaves that to us.
    let card = at.clone();
    popover.connect_unmap(move |p| {
        let (p, card) = (p.clone(), card.clone());
        glib::idle_add_local_once(move || { if p.parent().is_some() { p.unparent(); } drop(card); });
    });
    popover.popup();
}
