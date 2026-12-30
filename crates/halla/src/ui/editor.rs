//! The note editor, a dialog over the grid. Everything typed is saved to the store after a short
//! pause and when the dialog closes; there is no save button.
use super::{Context, card, labels, rich};
use adw::prelude::*;
use gtk4::{gdk, gio, glib};
use halla_core::{Note, NoteKind};
use sourceview5::prelude::BufferExt as _;
use std::{cell::{Cell, RefCell}, collections::HashMap, rc::{Rc, Weak}, time::Duration};

const SAVE_AFTER: Duration = Duration::from_millis(400);

/// What a row in a list shows.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind { Item, Add, Done }

mod row {
    use super::*;
    use glib::{Properties, subclass::prelude::*};

    #[derive(Default, Properties)]
    #[properties(wrapper_type = super::Row)]
    pub struct Row {
        #[property(get, set)]
        pub id: RefCell<String>,
        #[property(get, set)]
        pub text: RefCell<String>,
        #[property(get, set)]
        pub checked: Cell<bool>,
        #[property(get, set)]
        pub indented: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Row {
        const NAME: &'static str = "HallaItemRow";
        type Type = super::Row;
    }

    #[glib::derived_properties]
    impl ObjectImpl for Row {}
}

glib::wrapper! { pub struct Row(ObjectSubclass<row::Row>); }

const ADD: &str = "+add";
const DONE: &str = "+done";

impl Row {
    fn new(id: &str, text: &str, checked: bool, indented: bool) -> Self {
        glib::Object::builder().property("id", id).property("text", text).property("checked", checked).property("indented", indented).build()
    }
    fn kind(&self) -> Kind { match self.id().as_str() { ADD => Kind::Add, DONE => Kind::Done, _ => Kind::Item } }
}

struct Editor {
    ctx: Rc<Context>,
    /// `None` until something is typed, so a note opened by accident leaves nothing behind.
    id: RefCell<Option<String>>,
    kind: NoteKind,
    /// For a note not created yet.
    label: Option<String>,
    dialog: adw::Dialog,
    title: gtk4::Text,
    body: Rc<rich::Body>,
    rows: gio::ListStore,
    items: gtk4::ListView,
    pin: gtk4::ToggleButton,
    root: adw::ToolbarView,
    shared: gtk4::Label,
    pictures: gtk4::Box,
    shown_media: RefCell<Vec<String>>,
    swatches: Vec<gtk4::Button>,
    /// Item texts typed but not saved yet, by ID.
    typed: RefCell<HashMap<String, String>>,
    text_dirty: Cell<bool>,
    title_dirty: Cell<bool>,
    timer: RefCell<Option<glib::SourceId>>,
    /// Set while widgets are filled in from the store, so that doesn't count as typing.
    filling: Cell<bool>,
    show_done: Cell<bool>,
    /// The item to put the cursor in once its row exists, and at which character.
    focus: RefCell<Option<(String, i32)>>,
    /// Text fields of the rows on screen.
    fields: RefCell<Vec<(glib::WeakRef<gtk4::ListItem>, glib::WeakRef<gtk4::TextView>)>>,
}

thread_local! {
    /// The open editor, so that a sync can update it.
    static OPEN: RefCell<Weak<Editor>> = const { RefCell::new(Weak::new()) };
}

pub fn open(ctx: &Rc<Context>, id: &str) {
    let note = ctx.engine.store().note(id);
    match note {
        Ok(n) => show(ctx, Some(n), NoteKind::Text, None),
        Err(e) => tracing::warn!("opening a note: {e}"),
    }
}

pub fn create(ctx: &Rc<Context>, kind: NoteKind, label: Option<String>) {
    // Ctrl+N inside an open note closes that one first.
    if let Some(e) = OPEN.with(|o| o.borrow().upgrade()) { e.dialog.force_close(); }
    show(ctx, None, kind, label);
}

fn plain_button(icon: &str, tip: &str) -> gtk4::Button { gtk4::Button::builder().icon_name(icon).tooltip_text(tip).build() }

fn show(ctx: &Rc<Context>, note: Option<Note>, kind: NoteKind, label: Option<String>) {
    let kind = note.as_ref().map_or(kind, |n| n.kind);
    let trashed = note.as_ref().is_some_and(|n| n.trashed);
    let title = gtk4::Text::builder().placeholder_text("Title").css_classes(["halla-title"]).margin_start(18).margin_end(18).margin_top(4).margin_bottom(6).editable(!trashed).build();

    // A GtkSourceView only so libspelling can check it, as in Bubo.
    let buffer = sourceview5::Buffer::builder().highlight_syntax(false).build();
    buffer.set_style_scheme(None);
    let view = sourceview5::View::builder().buffer(&buffer).wrap_mode(gtk4::WrapMode::WordChar).accepts_tab(false).editable(!trashed)
        .left_margin(18).right_margin(18).top_margin(4).bottom_margin(18).vexpand(true).css_classes(["halla-body"]).build();
    let spelling = libspelling::TextBufferAdapter::new(&buffer, &libspelling::Checker::default());
    view.set_extra_menu(Some(&spelling.menu_model()));
    view.insert_action_group("spelling", Some(&spelling));
    spelling.set_enabled(crate::settings::shared().borrow().spell_check && !trashed);

    let rows = gio::ListStore::new::<Row>();
    let items = gtk4::ListView::builder().model(&gtk4::NoSelection::new(Some(rows.clone()))).css_classes(["halla-items"]).tab_behavior(gtk4::ListTabBehavior::Item).build();
    let inner: gtk4::Widget = if kind == NoteKind::Text { view.clone().upcast() } else { items.clone().upcast() };
    let scroll = gtk4::ScrolledWindow::builder().child(&inner).hscrollbar_policy(gtk4::PolicyType::Never).propagate_natural_height(true).min_content_height(220).vexpand(true).build();
    let pictures = gtk4::Box::builder().orientation(gtk4::Orientation::Horizontal).spacing(6).homogeneous(true).visible(false).margin_start(12).margin_end(12).margin_bottom(6).build();
    let shared = gtk4::Label::builder().xalign(0.0).ellipsize(gtk4::pango::EllipsizeMode::End).css_classes(["dim-label", "caption"]).margin_start(18).margin_end(18).margin_top(6).margin_bottom(8).visible(false).build();
    let content = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    for w in [pictures.upcast_ref::<gtk4::Widget>(), title.upcast_ref(), scroll.upcast_ref(), shared.upcast_ref()] { content.append(w); }

    let header = adw::HeaderBar::builder().show_title(false).build();
    let root = adw::ToolbarView::builder().content(&content).css_classes(["halla-editor"]).build();
    root.add_top_bar(&header);
    let dialog = adw::Dialog::builder().title("Note").child(&root).content_width(620).content_height(640).build();
    let pin = gtk4::ToggleButton::builder().icon_name("view-pin-symbolic").tooltip_text("Pin").build();
    let palette = gtk4::Grid::builder().row_spacing(8).column_spacing(8).build();
    let swatches: Vec<gtk4::Button> = card::COLORS.iter().enumerate().map(|(i, (color, name))| {
        let b = gtk4::Button::builder().css_classes(["halla-swatch", "halla-tint"]).tooltip_text(*name).build();
        b.add_css_class(&format!("halla-{color}"));
        palette.attach(&b, i as i32 % 6, i as i32 / 6, 1, 1);
        b
    }).collect();

    // The body only reports typing once the editor exists.
    let to_editor: Rc<RefCell<Weak<Editor>>> = Rc::default();
    let body = rich::Body::new(&view, glib::clone!(#[strong] to_editor, move || if let Some(e) = to_editor.borrow().upgrade() { e.typed(|| e.text_dirty.set(true)); }));
    if kind == NoteKind::Text && !trashed { root.add_bottom_bar(&body.bar); }
    let e = Rc::new(Editor {
        ctx: ctx.clone(), id: RefCell::new(note.as_ref().map(|n| n.id.clone())), kind, label, dialog, title, body, rows, items, pin, root, shared, pictures, swatches,
        shown_media: RefCell::default(), typed: RefCell::default(), text_dirty: Cell::default(), title_dirty: Cell::default(), timer: RefCell::default(), filling: Cell::default(),
        show_done: Cell::default(), focus: RefCell::default(), fields: RefCell::default(),
    });
    to_editor.replace(Rc::downgrade(&e));
    OPEN.with(|o| o.replace(Rc::downgrade(&e)));

    // ── buttons ──
    if trashed {
        let restore = gtk4::Button::builder().label("Restore").build();
        restore.connect_clicked(glib::clone!(#[weak] e, move |_| { e.dialog.close(); if let Some(id) = e.id.borrow().as_ref() { e.ctx.restore(id); } }));
        let delete = plain_button("user-trash-symbolic", "Delete forever");
        delete.connect_clicked(glib::clone!(#[weak] e, move |_| { e.dialog.close(); if let Some(id) = e.id.borrow().as_ref() { e.ctx.delete_forever(id); } }));
        header.pack_start(&restore);
        header.pack_start(&delete);
    } else {
        e.pin.connect_toggled(glib::clone!(#[weak] e, move |b| if !e.filling.get() { let on = b.is_active(); e.on_note(|s, id| s.set_pinned(id, on)); }));
        for (b, (color, _)) in e.swatches.iter().zip(card::COLORS) {
            b.connect_clicked(glib::clone!(#[weak] e, move |b| {
                e.on_note(|s, id| s.set_color(id, color));
                if let Some(p) = b.ancestor(gtk4::Popover::static_type()).and_downcast::<gtk4::Popover>() { p.popdown(); }
            }));
        }
        let color = gtk4::MenuButton::builder().icon_name("color-select-symbolic").tooltip_text("Colour").popover(&gtk4::Popover::builder().child(&palette).build()).build();
        let weak = Rc::downgrade(&e);
        let tag = gtk4::MenuButton::builder().icon_name("user-bookmarks-symbolic").tooltip_text("Labels").popover(&labels::picker(ctx, move || weak.upgrade()?.ensure())).build();
        let archive = plain_button("folder-symbolic", "Archive or unarchive");
        archive.connect_clicked(glib::clone!(#[weak] e, move |_| {
            e.dialog.close();
            if let Some(id) = e.id.borrow().as_ref() { let on = e.ctx.engine.store().note(id).is_ok_and(|n| n.archived); e.ctx.archive(id, !on); }
        }));
        let trash = plain_button("user-trash-symbolic", "Move to trash");
        trash.connect_clicked(glib::clone!(#[weak] e, move |_| { e.dialog.close(); if let Some(id) = e.id.borrow().as_ref() { e.ctx.trash(id); } }));
        header.pack_start(&e.pin);
        header.pack_start(&color);
        header.pack_start(&tag);
        header.pack_end(&trash);
        header.pack_end(&archive);
    }

    // ── typing ──
    e.title.connect_changed(glib::clone!(#[weak] e, move |_| e.typed(|| e.title_dirty.set(true))));
    e.title.connect_activate(glib::clone!(#[weak] e, move |_| match e.kind {
        NoteKind::Text => { e.body.view.grab_focus(); }
        NoteKind::List => match e.rows.item(0).and_downcast::<Row>() { Some(r) if r.kind() == Kind::Item => e.focus_item(&r.id(), 0), _ => e.add_item() },
    }));
    if kind == NoteKind::List { e.items.set_factory(Some(&factory(&e, !trashed))); }

    // The dialog owns the editor: when it's gone, so is this.
    let owner = RefCell::new(Some(e.clone()));
    e.dialog.connect_closed(move |_| if let Some(e) = owner.take() { e.save(); });

    match &note {
        Some(n) => e.fill(n),
        None => { e.tint("DEFAULT"); e.fill_items(&[], !trashed); }
    }
    e.dialog.present(Some(&ctx.window));
    if note.is_none() { if kind == NoteKind::Text { e.body.view.grab_focus(); } else { e.title.grab_focus(); } }
}

/// Save what was typed in the open note, if there is one.
pub fn save_open() {
    if let Some(e) = OPEN.with(|o| o.borrow().upgrade()) { e.save(); }
}

/// Something changed in the store: show it if this note is open.
pub fn refresh() {
    let Some(e) = OPEN.with(|o| o.borrow().upgrade()) else { return };
    let Some(id) = e.id.borrow().clone() else { return };
    // Typing not saved yet is newer than the store; saving comes back here.
    if e.title_dirty.get() || e.text_dirty.get() || !e.typed.borrow().is_empty() { return; }
    let note = e.ctx.engine.store().note(&id);
    match note {
        Ok(n) => e.fill(&n),
        // Deleted elsewhere.
        Err(_) => { e.dialog.close(); }
    }
}

impl Editor {
    /// The note's ID, creating it if it doesn't exist yet.
    fn ensure(&self) -> Option<String> {
        if let Some(id) = self.id.borrow().clone() { return Some(id); }
        let (kind, label) = (self.kind, self.label.clone());
        let id = self.ctx.edit(|s| {
            let id = if kind == NoteKind::Text { s.create_note("", "")? } else { s.create_list("", &[])? };
            if let Some(l) = label { s.set_label(&id, &l, true)?; }
            Ok(id)
        })?;
        self.id.replace(Some(id.clone()));
        Some(id)
    }

    fn on_note(&self, f: impl FnOnce(&mut halla_core::Store, &str) -> halla_core::Result<()>) {
        if self.ensure().is_none() { return; }
        self.save();
        // Saving may have had to start a new note.
        let Some(id) = self.id.borrow().clone() else { return };
        self.ctx.edit(|s| f(s, &id));
    }

    /// Note that something was typed, and save soon.
    fn typed(self: &Rc<Self>, mark: impl FnOnce()) {
        if self.filling.get() { return; }
        mark();
        if self.timer.borrow().is_some() { return; }
        let me = Rc::downgrade(self);
        self.timer.replace(Some(glib::timeout_add_local_once(SAVE_AFTER, move || if let Some(me) = me.upgrade() { me.timer.take(); me.save(); })));
    }

    fn save(&self) {
        if let Some(t) = self.timer.take() { t.remove(); }
        let title = self.title_dirty.get().then(|| self.title.text().to_string());
        let body = self.text_dirty.get().then(|| self.body.rich());
        let items = self.typed.borrow().clone();
        // Nothing typed yet, or typed and erased again.
        if self.id.borrow().is_none() && title.as_deref().unwrap_or("").is_empty() && body.as_ref().is_none_or(|b| b.text.is_empty()) { return; }
        if title.is_none() && body.is_none() && items.is_empty() { return; }
        let Some(id) = self.ensure() else { return };
        let mut moved = false;
        self.ctx.edit(|s| {
            match s.note(&id) {
                Ok(note) => {
                    if let Some(t) = &title { s.set_title(&id, t)?; }
                    if let Some(b) = &body { s.set_body(&id, &b.text, &b.attrs)?; }
                    for (item, text) in &items {
                        if note.items.iter().any(|i| i.id == *item) { s.set_item_text(&id, item, text)?; } else { self.restore_item(s, &note, item, text)?; }
                    }
                }
                Err(halla_core::Error::NotFound(_)) => { self.restore_note(s)?; moved = true; }
                Err(e) => return Err(e),
            }
            // Only now, so that after an error it's all still here to be saved next time. Before the
            // redraw, which leaves unsaved text alone.
            self.title_dirty.set(false);
            self.text_dirty.set(false);
            self.typed.borrow_mut().clear();
            Ok(())
        });
        if moved { self.ctx.toast.add_toast(adw::Toast::new("This note was deleted elsewhere. What you had open is now a new note.")); }
    }

    /// An item was deleted elsewhere while it was typed in: put it back where it was.
    fn restore_item(&self, s: &mut halla_core::Store, note: &Note, item: &str, text: &str) -> halla_core::Result<()> {
        if text.is_empty() { return Ok(()); }
        let rows: Vec<String> = self.rows.iter::<Row>().flatten().map(|r| r.id()).collect();
        let at = rows.iter().position(|r| r == item).unwrap_or(0);
        let above = rows[..at].iter().rev().find(|r| note.items.iter().any(|i| i.id == **r));
        let new = match above { Some(a) => s.insert_item(&note.id, a, text)?, None => s.add_item(&note.id, text, None)? };
        // Keep the cursor in it too.
        self.focus.replace(Some((new, -1)));
        Ok(())
    }

    /// The whole note was deleted elsewhere while it was typed in: make a new one of it.
    fn restore_note(&self, s: &mut halla_core::Store) -> halla_core::Result<()> {
        let title = self.title.text();
        let new = if self.kind == NoteKind::Text {
            let (new, body) = (s.create_note(&title, "")?, self.body.rich());
            s.set_body(&new, &body.text, &body.attrs)?;
            new
        } else {
            let new = s.create_list(&title, &[])?;
            let mut top: Option<String> = None;
            for r in self.rows.iter::<Row>().flatten().filter(|r| r.kind() == Kind::Item) {
                let id = s.add_item(&new, &r.text(), top.as_deref().filter(|_| r.indented()))?;
                if r.checked() { s.set_checked(&new, &id, true)?; }
                if !r.indented() { top = Some(id); }
            }
            new
        };
        self.id.replace(Some(new));
        Ok(())
    }

    fn tint(&self, color: &str) {
        card::tint(&self.root, color);
        for (b, (c, _)) in self.swatches.iter().zip(card::COLORS) { if c == color { b.add_css_class("halla-current") } else { b.remove_css_class("halla-current") } }
    }

    /// Show the note as stored, touching only what differs so the cursor stays put.
    fn fill(&self, n: &Note) {
        self.filling.set(true);
        if self.title.text() != n.title {
            let at = self.title.position();
            self.title.set_text(&n.title);
            self.title.set_position(at);
        }
        if n.kind == NoteKind::Text { self.body.set(&n.text, &n.format); }
        self.pin.set_active(n.pinned);
        self.pin.set_tooltip_text(Some(if n.pinned { "Unpin" } else { "Pin" }));
        self.tint(&n.color);
        self.shared.set_visible(n.collaborators.len() > 1);
        self.shared.set_label(&format!("Shared: {}", n.collaborators.join(", ")));
        let media: Vec<String> = n.media.iter().map(|m| m.id.clone()).collect();
        if *self.shown_media.borrow() != media {
            while let Some(c) = self.pictures.first_child() { self.pictures.remove(&c); }
            for m in n.media.iter().filter(|m| m.kind != "AUDIO") { self.pictures.append(&card::picture(&self.ctx, n, m, 260)); }
            self.pictures.set_visible(self.pictures.first_child().is_some());
            self.shown_media.replace(media);
        }
        if n.kind == NoteKind::List { self.fill_items(&n.items, !n.trashed); }
        self.filling.set(false);
    }

    fn fill_items(&self, items: &[halla_core::Item], editable: bool) {
        if self.kind == NoteKind::Text { return; }
        let row = |i: &halla_core::Item| Row::new(&i.id, &i.text, i.checked, i.parent.is_some());
        let mut want: Vec<Row> = items.iter().filter(|i| !i.checked).map(row).collect();
        if editable { want.push(Row::new(ADD, "", false, false)); }
        let done = items.iter().filter(|i| i.checked).count();
        if done > 0 {
            want.push(Row::new(DONE, &format!("{done} checked item{}", if done == 1 { "" } else { "s" }), self.show_done.get(), false));
            if self.show_done.get() { want.extend(items.iter().filter(|i| i.checked).map(row)); }
        }
        // Replace only the stretch of rows that changed; the others keep their widgets and focus.
        let have: Vec<Row> = self.rows.iter::<Row>().flatten().collect();
        let head = have.iter().zip(&want).take_while(|(a, b)| a.id() == b.id()).count();
        let tail = have[head..].iter().rev().zip(want[head..].iter().rev()).take_while(|(a, b)| a.id() == b.id()).count();
        let same = have[..head].iter().zip(&want[..head]).chain(have[have.len() - tail..].iter().zip(&want[want.len() - tail..]));
        for (old, new) in same {
            if old.text() != new.text() { old.set_text(new.text()); }
            if old.checked() != new.checked() { old.set_checked(new.checked()); }
            if old.indented() != new.indented() { old.set_indented(new.indented()); }
        }
        if have.len() != head + tail || want.len() != head + tail {
            self.rows.splice(head as u32, (have.len() - head - tail) as u32, &want[head..want.len() - tail]);
        }
    }

    /// Change a list item, keeping what was typed so far.
    fn on_item<T>(&self, f: impl FnOnce(&mut halla_core::Store, &str) -> halla_core::Result<T>) -> Option<T> {
        self.ensure()?;
        self.save();
        let id = self.id.borrow().clone()?;
        self.ctx.edit(|s| f(s, &id))
    }

    fn add_item(self: &Rc<Self>) {
        if let Some(new) = self.on_item(|s, l| s.add_item(l, "", None)) { self.focus_item(&new, 0); }
    }

    /// Put the cursor in an item, scrolling to it first if needed.
    fn focus_item(self: &Rc<Self>, id: &str, at: i32) {
        let Some(index) = self.rows.iter::<Row>().flatten().position(|r| r.id() == id) else { return };
        self.focus.replace(Some((id.to_owned(), at)));
        self.items.scroll_to(index as u32, gtk4::ListScrollFlags::NONE, None);
        // The row may only get its widgets on the next frame.
        glib::timeout_add_local_once(Duration::from_millis(20), glib::clone!(#[weak(rename_to = me)] self, move || me.apply_focus()));
    }

    fn apply_focus(&self) {
        let Some((id, at)) = self.focus.borrow().clone() else { return };
        self.fields.borrow_mut().retain(|(li, _)| li.upgrade().is_some());
        let field = self.fields.borrow().iter().find_map(|(li, f)| (li.upgrade()?.item().and_downcast::<Row>()?.id() == id).then(|| f.upgrade()).flatten());
        if let Some(f) = field {
            self.focus.take();
            let b = f.buffer();
            b.place_cursor(&b.iter_at_offset(if at < 0 { b.char_count() } else { at.min(b.char_count()) }));
            f.grab_focus();
        }
    }

    fn enter(self: &Rc<Self>, row: &Row, field: &gtk4::TextView) {
        // Enter splits the item at the cursor.
        let b = field.buffer();
        b.delete_selection(true, true);
        let (cut, id) = (b.iter_at_offset(b.cursor_position()), row.id());
        let rest = b.text(&cut, &b.end_iter(), true).to_string();
        if !rest.is_empty() { b.delete(&mut cut.clone(), &mut b.end_iter()); }
        if let Some(new) = self.on_item(|s, l| s.insert_item(l, &id, &rest)) { self.focus_item(&new, 0); }
    }

    /// Backspace at the start: join with the item above.
    fn join(self: &Rc<Self>, row: &Row) {
        let Some(index) = self.rows.find(row) else { return };
        let above = index.checked_sub(1).and_then(|i| self.rows.item(i)).and_downcast::<Row>().filter(|r| r.kind() == Kind::Item);
        let (id, text) = (row.id(), row.text());
        let Some(above) = above else {
            if text.is_empty() { self.on_item(|s, l| s.delete_item(l, &id)); }
            return;
        };
        let (to, joined, at) = (above.id(), format!("{}{text}", above.text()), above.text().chars().count() as i32);
        // Leave the row before it goes: GTK drops the focus along with a removed row, and does so
        // late enough to undo a new one.
        self.focus.replace(Some((to.clone(), at)));
        self.apply_focus();
        self.on_item(|s, l| { if !text.is_empty() { s.set_item_text(l, &to, &joined)?; } s.delete_item(l, &id) });
        self.focus_item(&to, at);
    }

    fn indent(&self, row: &Row, on: bool) {
        let (id, me) = (row.id(), self.id.borrow().clone());
        let Some(note) = me.and_then(|n| self.ctx.engine.store().note(&n).ok()) else { return };
        if !on { if row.indented() { self.on_item(|s, l| s.set_item_parent(l, &id, None)); } return; }
        // Under the nearest top-level item above; two levels are all Keep has.
        let Some(index) = note.items.iter().position(|i| i.id == id) else { return };
        if row.indented() || note.items.iter().any(|i| i.parent.as_ref() == Some(&id)) { return; }
        let Some(parent) = note.items[..index].iter().rev().find(|i| i.parent.is_none() && !i.checked) else { return };
        self.on_item(|s, l| s.set_item_parent(l, &id, Some(&parent.id)));
    }
}

/// Builds the widgets of a row once; they are reused for other items while scrolling.
fn factory(e: &Rc<Editor>, editable: bool) -> gtk4::SignalListItemFactory {
    let factory = gtk4::SignalListItemFactory::new();
    let weak = Rc::downgrade(e);
    factory.connect_setup(move |_, li| {
        let (Some(e), Some(li)) = (weak.upgrade(), li.downcast_ref::<gtk4::ListItem>()) else { return };
        // Focus goes to the text field, not to the row around it.
        li.set_focusable(false);
        li.set_activatable(false);
        let handle = gtk4::Image::builder().icon_name("list-drag-handle-symbolic").css_classes(["halla-handle"]).tooltip_text("Drag to move").valign(gtk4::Align::Start).margin_top(9).visible(editable).build();
        let check = gtk4::CheckButton::builder().valign(gtk4::Align::Start).margin_top(3).sensitive(editable).build();
        check.update_property(&[gtk4::accessible::Property::Label("Done")]);
        let field = gtk4::TextView::builder().wrap_mode(gtk4::WrapMode::WordChar).accepts_tab(false).hexpand(true).editable(editable).top_margin(7).bottom_margin(7).left_margin(4).css_classes(["halla-item"]).build();
        let remove = gtk4::Button::builder().icon_name("window-close-symbolic").tooltip_text("Delete item").css_classes(["flat", "circular", "halla-handle"]).valign(gtk4::Align::Start).visible(editable).build();
        let item = gtk4::Box::builder().spacing(4).build();
        item.append(&handle); item.append(&check); item.append(&field); item.append(&remove);
        let add = gtk4::Button::builder().child(&adw::ButtonContent::builder().icon_name("list-add-symbolic").label("List item").build()).halign(gtk4::Align::Start).css_classes(["flat"]).build();
        let done = gtk4::Button::builder().child(&adw::ButtonContent::new()).halign(gtk4::Align::Start).css_classes(["flat"]).build();
        let all = gtk4::Box::builder().margin_start(8).margin_end(8).build();
        all.append(&item); all.append(&add); all.append(&done);
        item.set_hexpand(true);
        li.set_child(Some(&all));
        e.fields.borrow_mut().push((li.downgrade(), field.downgrade()));

        let current = { let li = li.downgrade(); move || li.upgrade()?.item().and_downcast::<Row>() };

        // ── from the row to the widgets ──
        let filling = Rc::new(Cell::new(false));
        let show: Rc<dyn Fn()> = Rc::new(glib::clone!(#[strong] current, #[strong] filling, #[weak] item, #[weak] add, #[weak] done, #[weak] handle, #[weak] check, #[weak] field, move || {
            let Some(row) = current() else { return };
            filling.set(true);
            let kind = row.kind();
            item.set_visible(kind == Kind::Item); add.set_visible(kind == Kind::Add); done.set_visible(kind == Kind::Done);
            match kind {
                Kind::Item => {
                    let b = field.buffer();
                    if b.text(&b.start_iter(), &b.end_iter(), true) != row.text() { b.set_text(&row.text()); }
                    check.set_active(row.checked());
                    item.set_margin_start(if row.indented() { 28 } else { 0 });
                    handle.set_visible(editable && !row.checked());
                    if row.checked() { field.add_css_class("halla-done"); } else { field.remove_css_class("halla-done"); }
                }
                Kind::Done => if let Some(c) = done.child().and_downcast::<adw::ButtonContent>() { c.set_label(&row.text()); c.set_icon_name(if row.checked() { "pan-down-symbolic" } else { "pan-end-symbolic" }); },
                Kind::Add => {}
            }
            filling.set(false);
        }));
        for prop in ["text", "checked", "indented"] {
            li.property_expression("item").chain_property::<Row>(prop).watch(None::<&glib::Object>, glib::clone!(#[strong] show, move || show()));
        }

        // ── from the widgets to the note ──
        field.buffer().connect_changed(glib::clone!(#[weak] e, #[strong] current, #[strong] filling, move |b| {
            if filling.get() { return; }
            let Some(row) = current() else { return };
            let text = b.text(&b.start_iter(), &b.end_iter(), true);
            row.set_text(text.as_str());
            e.typed(|| { e.typed.borrow_mut().insert(row.id(), text.into()); });
        }));
        check.connect_toggled(glib::clone!(#[weak] e, #[strong] current, #[strong] filling, move |c| {
            if filling.get() { return; }
            let (Some(row), on) = (current(), c.is_active()) else { return };
            // Not from inside the signal: the row may be removed by this.
            glib::idle_add_local_once(move || { e.on_item(|s, l| s.set_checked(l, &row.id(), on)); });
        }));
        remove.connect_clicked(glib::clone!(#[weak] e, #[strong] current, move |_| if let Some(row) = current() { glib::idle_add_local_once(move || { e.on_item(|s, l| s.delete_item(l, &row.id())); }); }));
        add.connect_clicked(glib::clone!(#[weak] e, move |_| e.add_item()));
        done.connect_clicked(glib::clone!(#[weak] e, move |_| { e.show_done.set(!e.show_done.get()); glib::idle_add_local_once(refresh); }));

        let keys = gtk4::EventControllerKey::builder().propagation_phase(gtk4::PropagationPhase::Capture).build();
        keys.connect_key_pressed(glib::clone!(#[weak] e, #[weak] field, #[strong] current, #[upgrade_or] glib::Propagation::Proceed, move |_, key, _, mods| {
            let Some(row) = current().filter(|_| editable) else { return glib::Propagation::Proceed };
            let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
            let b = field.buffer();
            match key {
                gdk::Key::Return | gdk::Key::KP_Enter if !shift => e.enter(&row, &field),
                gdk::Key::BackSpace if b.cursor_position() == 0 && !b.has_selection() => e.join(&row),
                gdk::Key::Tab if !row.indented() && !mods.contains(gdk::ModifierType::CONTROL_MASK) => e.indent(&row, true),
                gdk::Key::ISO_Left_Tab if row.indented() => e.indent(&row, false),
                // At the first or last line the arrows go on to the next item.
                gdk::Key::Up | gdk::Key::Down => {
                    let mut at = b.iter_at_offset(b.cursor_position());
                    let up = key == gdk::Key::Up;
                    if if up { field.backward_display_line(&mut at) } else { field.forward_display_line(&mut at) && at.offset() < b.char_count() } { return glib::Propagation::Proceed; }
                    let next = e.rows.find(&row).and_then(|i| if up { i.checked_sub(1) } else { Some(i + 1) }).and_then(|i| e.rows.item(i)).and_downcast::<Row>();
                    match next.filter(|r| r.kind() == Kind::Item) { Some(r) => e.focus_item(&r.id(), if up { -1 } else { 0 }), None => return glib::Propagation::Proceed }
                }
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        }));
        field.add_controller(keys);

        // ── dragging ──
        let drag = gtk4::DragSource::builder().actions(gdk::DragAction::MOVE).build();
        drag.connect_prepare(glib::clone!(#[strong] current, move |_, _, _| Some(gdk::ContentProvider::for_value(&current()?.to_value()))));
        drag.connect_drag_begin(glib::clone!(#[weak] item, move |d, _| d.set_icon(Some(&gtk4::WidgetPaintable::new(Some(&item))), 8, 8)));
        handle.add_controller(drag);
        let drop = gtk4::DropTarget::new(Row::static_type(), gdk::DragAction::MOVE);
        drop.connect_enter(glib::clone!(#[weak] all, #[strong] current, #[upgrade_or] gdk::DragAction::empty(), move |_, _, _| {
            if current().is_none_or(|r| r.checked() || r.kind() == Kind::Done) { return gdk::DragAction::empty(); }
            all.add_css_class("halla-drop");
            gdk::DragAction::MOVE
        }));
        drop.connect_leave(glib::clone!(#[weak] all, move |_| all.remove_css_class("halla-drop")));
        drop.connect_drop(glib::clone!(#[weak] e, #[weak] all, #[strong] current, #[upgrade_or] false, move |_, value, _, _| {
            all.remove_css_class("halla-drop");
            let (Ok(moved), Some(onto)) = (value.get::<Row>(), current()) else { return false };
            if onto.checked() || onto.kind() == Kind::Done { return false; }
            glib::idle_add_local_once(move || {
                e.on_item(|s, l| {
                    if onto.kind() == Kind::Item { return s.move_item(l, &moved.id(), &onto.id()); }
                    // Dropped on "List item": to the very end.
                    s.move_item_to_end(l, &moved.id())
                });
            });
            true
        }));
        all.add_controller(drop);
    });
    let weak = Rc::downgrade(e);
    factory.connect_bind(move |_, _| if let Some(e) = weak.upgrade() && e.focus.borrow().is_some() { glib::idle_add_local_once(move || e.apply_focus()); });
    factory
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Engine;
    use std::sync::Arc;

    fn wait(ms: u64) {
        let (end, main) = (std::time::Instant::now() + Duration::from_millis(ms), glib::MainContext::default());
        while std::time::Instant::now() < end { if !main.iteration(false) { std::thread::sleep(Duration::from_millis(2)); } }
    }
    fn texts(e: &Editor) -> Vec<String> { e.rows.iter::<Row>().flatten().map(|r| format!("{}{}", if r.indented() { "-" } else { "" }, if r.kind() == Kind::Add { "+".into() } else { r.text() })).collect() }
    fn row(e: &Editor, text: &str) -> Row { e.rows.iter::<Row>().flatten().find(|r| r.text() == text).unwrap() }
    fn field(e: &Editor, r: &Row) -> gtk4::TextView { e.fields.borrow().iter().find_map(|(li, f)| (li.upgrade()?.item()? == *r).then(|| f.upgrade()).flatten()).expect("on screen") }
    fn current() -> Rc<Editor> { OPEN.with(|o| o.borrow().upgrade()).expect("an open editor") }

    #[test]
    #[ignore = "opens a window; run explicitly with --ignored"]
    fn editing_notes_and_lists() {
        adw::init().unwrap();
        let window = adw::ApplicationWindow::builder().default_width(800).default_height(800).build();
        window.set_content(Some(&gtk4::Box::new(gtk4::Orientation::Vertical, 0)));
        window.present();
        let (remote, store) = crate::demo::account();
        let ctx = Rc::new(Context { engine: Engine::start(Arc::new(remote), None, store), window, toast: adw::ToastOverlay::new(), changed: RefCell::default() });
        let find = |title: &str| ctx.engine.store().notes().unwrap().into_iter().find(|n| n.title == title).unwrap().id;

        // Enter splits an item, and the cursor follows.
        open(&ctx, &find("Groceries"));
        wait(400);
        let e = current();
        assert_eq!(texts(&e), ["Milk", "-Oat", "-Whole", "Bread", "Cheese", "+", "1 checked item"]);
        let bread = row(&e, "Bread");
        let f = field(&e, &bread);
        f.buffer().place_cursor(&f.buffer().iter_at_offset(3));
        e.enter(&bread, &f);
        wait(200);
        assert_eq!(texts(&e)[3..6], ["Bre", "ad", "Cheese"]);
        assert!(field(&e, &row(&e, "ad")).has_focus(), "the cursor is in the new item");
        // And joining puts them back together.
        e.join(&row(&e, "ad"));
        wait(200);
        assert_eq!(texts(&e)[3..5], ["Bread", "Cheese"]);
        let f = field(&e, &row(&e, "Bread"));
        assert_eq!((f.has_focus(), f.buffer().cursor_position()), (true, 3), "focus is on {:?}", gtk4::prelude::GtkWindowExt::focus(&e.ctx.window));
        e.indent(&row(&e, "Cheese"), true);
        assert_eq!(texts(&e)[4], "-Cheese");
        // Something typed is kept when the list changes right after, before the pause is over.
        field(&e, &row(&e, "Bread")).buffer().set_text("Rye bread");
        e.indent(&row(&e, "Cheese"), false);
        assert_eq!(texts(&e)[3..5], ["Rye bread", "Cheese"]);
        let id = row(&e, "Milk").id();
        e.on_item(|s, l| s.set_checked(l, &id, true));
        assert_eq!(texts(&e), ["Rye bread", "Cheese", "+", "4 checked items"]);
        e.show_done.set(true);
        refresh();
        assert_eq!(texts(&e).len(), 8);
        e.dialog.force_close();
        drop((e, bread, f));
        wait(500);
        assert!(OPEN.with(|o| o.borrow().upgrade()).is_none(), "a closed editor is freed");

        // A note opened and left empty leaves nothing behind; a typed one is saved on closing.
        let count = || ctx.engine.store().notes().unwrap().len();
        let before = count();
        create(&ctx, NoteKind::Text, None);
        wait(100);
        current().dialog.force_close();
        wait(400);
        assert_eq!(count(), before);
        create(&ctx, NoteKind::Text, None);
        wait(100);
        current().body.view.buffer().set_text("Just typed");
        current().dialog.force_close();
        wait(400);
        assert_eq!(count(), before + 1);
        let new = ctx.engine.store().notes().unwrap()[0].clone();
        assert_eq!(new.text, "Just typed");

        // A change from elsewhere shows up without moving the cursor.
        open(&ctx, &new.id);
        wait(200);
        let e = current();
        let b = e.body.view.buffer();
        b.place_cursor(&b.iter_at_offset(4));
        ctx.edit(|s| s.set_text(&new.id, "Just typed, and more"));
        assert_eq!((e.body.rich().text.as_str(), b.cursor_position()), ("Just typed, and more", 4));
        e.dialog.force_close();
        drop((e, b));

        // Formatting: typing continues it, Enter ends a heading, and undo brings it back.
        use halla_core::format::{BOLD, ITALIC, heading_attr};
        create(&ctx, NoteKind::Text, None);
        wait(100);
        let e = current();
        let (body, b) = (e.body.clone(), e.body.view.buffer());
        let (h1, h2) = (heading_attr(1), heading_attr(2));
        body.toggle_heading(1);
        b.insert_at_cursor("Big");
        b.insert_at_cursor("\n");
        b.insert_at_cursor("a ");
        body.toggle(BOLD);
        b.insert_at_cursor("b");
        b.insert_at_cursor("c");
        body.toggle(BOLD);
        b.insert_at_cursor(" d");
        assert_eq!((body.rich().text.as_str(), body.rich().attrs), ("Big\na bc d", vec![0, 0, 0, h1, 0, 0, BOLD, BOLD, 0, 0, 0]));
        b.place_cursor(&b.iter_at_offset(7));
        b.insert_at_cursor("X");
        assert_eq!(body.rich().attrs[6..9], [BOLD; 3], "typed inside bold");
        // Splitting a heading keeps both parts; joining it with the next line keeps the heading.
        b.insert(&mut b.iter_at_offset(1), "\n");
        assert_eq!(body.rich().attrs[..5], [0, h1, 0, 0, h1]);
        b.delete(&mut b.iter_at_offset(1), &mut b.iter_at_offset(2));
        b.delete(&mut b.iter_at_offset(3), &mut b.iter_at_offset(4));
        assert_eq!((body.rich().text.as_str(), *body.rich().attrs.last().unwrap()), ("Biga bXc d", h1));
        let before = body.rich();
        b.select_range(&b.iter_at_offset(0), &b.iter_at_offset(4));
        body.toggle(ITALIC);
        assert_eq!(body.rich().attrs[..4], [ITALIC; 4]);
        body.toggle_heading(2);
        assert_eq!(*body.rich().attrs.last().unwrap(), h2);
        body.undo_once(); body.undo_once();
        assert_eq!(body.rich(), before);
        body.redo_once();
        assert_eq!(body.rich().attrs[..4], [ITALIC; 4]);
        let want = body.rich();
        e.dialog.force_close();
        drop((e, b, body));
        wait(400);
        let saved = ctx.engine.store().notes().unwrap()[0].clone();
        assert_eq!((saved.text, saved.format), (want.text.clone(), want.visible()));
        // Reopened, it looks the same, and a change of formatting from elsewhere shows up.
        open(&ctx, &saved.id);
        wait(200);
        let e = current();
        assert_eq!(e.body.rich(), want);
        ctx.edit(|s| s.set_body(&saved.id, &want.text, &[]));
        assert!(e.body.rich().visible().is_empty());
        e.body.view.buffer().set_text("");
        e.dialog.force_close();
        drop(e);

        // Other line breaks become normal ones, whether typed, pasted or stored.
        create(&ctx, NoteKind::Text, None);
        wait(100);
        let e = current();
        e.body.view.buffer().set_text("Title\r\nrest\rmore\u{2029}end");
        assert_eq!(e.body.rich().text, "Title\nrest\nmore\nend");
        e.body.view.buffer().place_cursor(&e.body.view.buffer().start_iter());
        e.body.toggle_heading(1);
        assert_eq!(e.body.rich().attrs[5], h1);
        e.body.set("a\rb\r\nBig\nc", &[0, 0, 0, 0, 0, 0, 0, 0, h1, 0, 0]);
        assert_eq!((e.body.rich().text.as_str(), e.body.rich().attrs), ("a\nb\nBig\nc", vec![0, 0, 0, 0, 0, 0, 0, h1, 0, 0]));
        e.dialog.force_close();
        drop(e);

        // Deleted elsewhere while typing: an item comes back in its place, a note as a new one.
        let list = ctx.edit(|s| s.create_list("Trip", &["one", "two", "three"])).unwrap();
        open(&ctx, &list);
        wait(200);
        let e = current();
        let two = row(&e, "two");
        field(&e, &two).buffer().set_text("two and more");
        ctx.edit(|s| s.delete_item(&list, &two.id()));
        wait(700);
        assert_eq!(texts(&e), ["one", "two and more", "three", "+"]);
        assert!(field(&e, &row(&e, "two and more")).has_focus(), "typing can go on");
        field(&e, &row(&e, "three")).buffer().set_text("3");
        ctx.edit(|s| s.delete_note(&list));
        wait(700);
        let new = e.id.borrow().clone().unwrap();
        assert_ne!(new, list);
        assert_eq!(ctx.engine.store().note(&new).unwrap().items.iter().map(|i| i.text.clone()).collect::<Vec<_>>(), ["one", "two and more", "3"]);
        assert_eq!(texts(&e), ["one", "two and more", "3", "+"]);
        e.dialog.force_close();
        drop((e, two));
        wait(400);
        create(&ctx, NoteKind::Text, None);
        wait(100);
        let e = current();
        e.body.view.buffer().set_text("Draft");
        e.save();
        let old = e.id.borrow().clone().unwrap();
        e.body.view.buffer().set_text("Draft two");
        ctx.edit(|s| s.delete_note(&old));
        e.dialog.force_close();
        drop(e);
        wait(400);
        assert_eq!(ctx.engine.store().notes().unwrap()[0].text, "Draft two");

        // A card can go away while its menu is open, or because of what was chosen in it.
        for chosen in [true, false] {
            let holder = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
            ctx.window.set_content(Some(&holder));
            let note = ctx.engine.store().notes().unwrap()[0].clone();
            let card = card::card(&ctx, &note);
            holder.append(&card);
            wait(200);
            card::menu(&ctx, &card, &note, 5.0, 5.0);
            wait(200);
            let menu = card.last_child().and_downcast::<gtk4::PopoverMenu>().expect("an open menu");
            assert!(menu.is_mapped());
            if chosen { menu.popdown(); }
            holder.remove(&card);
            let gone = (glib::object::ObjectExt::downgrade(&card), glib::object::ObjectExt::downgrade(&menu));
            drop((card, menu));
            wait(400);
            assert!(gone.0.upgrade().is_none() && gone.1.upgrade().is_none(), "both are freed");
        }

        // A long list only makes widgets for what is on screen.
        let id = find("Everything I might pack");
        let start = std::time::Instant::now();
        open(&ctx, &id);
        wait(300);
        let e = current();
        eprintln!("500 items: {} rows built, open after {:?} (300 ms of it waiting)", e.fields.borrow().len(), start.elapsed());
        assert!(e.rows.n_items() > 500 && e.fields.borrow().len() < 300);
        let last = row(&e, "Thing number 499");
        e.focus_item(&last.id(), 0);
        wait(400);
        assert!(field(&e, &last).has_focus(), "far-away items can be focused");
    }
}
