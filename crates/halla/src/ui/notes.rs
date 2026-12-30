//! The main view: sections and labels on the left, a grid of notes on the right.
use super::{Context, card, editor, labels, masonry::Masonry, prefs};
use crate::engine::Event;
use adw::prelude::*;
use gtk4::{gio, glib};
use halla_core::{Label, Note, NoteKind};
use std::{cell::{Cell, RefCell}, collections::HashMap, rc::Rc};

#[derive(Clone, PartialEq, Debug)]
enum Section { Notes, Label(Label), Archive, Trash }

impl Section {
    fn title(&self) -> &str { match self { Self::Notes => "Notes", Self::Label(l) => &l.name, Self::Archive => "Archive", Self::Trash => "Trash" } }
    fn icon(&self) -> &str { match self { Self::Notes => "view-grid-symbolic", Self::Label(_) => "user-bookmarks-symbolic", Self::Archive => "folder-symbolic", Self::Trash => "user-trash-symbolic" } }
    fn holds(&self, n: &Note) -> bool {
        match self {
            Self::Notes => !n.archived && !n.trashed,
            Self::Label(l) => !n.trashed && n.labels.iter().any(|x| x.id == l.id),
            Self::Archive => n.archived && !n.trashed,
            Self::Trash => n.trashed,
        }
    }
}

fn matches(n: &Note, words: &[String]) -> bool {
    let text = std::iter::once(n.title.as_str()).chain([n.text.as_str()]).chain(n.items.iter().map(|i| i.text.as_str())).chain(n.labels.iter().map(|l| l.name.as_str())).collect::<Vec<_>>().join("\n").to_lowercase();
    words.iter().all(|w| text.contains(w))
}

pub struct NotesView {
    pub widget: adw::NavigationSplitView,
    ctx: Rc<Context>,
    sections: gtk4::ListBox,
    shown: RefCell<Vec<Section>>,
    current: RefCell<Section>,
    rebuilding: Cell<bool>,
    title: adw::WindowTitle,
    search: gtk4::SearchEntry,
    pages: gtk4::Stack,
    empty: adw::StatusPage,
    pinned: (gtk4::Label, Masonry),
    others: (gtk4::Label, Masonry),
    scroll: gtk4::ScrolledWindow,
    cards: RefCell<HashMap<String, (Note, gtk4::Widget)>>,
    status: RefCell<String>,
    loaded: Cell<bool>,
}

impl NotesView {
    pub fn new(ctx: &Rc<Context>, signed_out: impl Fn() + 'static) -> Rc<Self> {
        // ── sidebar ──
        let sections = gtk4::ListBox::builder().css_classes(["navigation-sidebar"]).build();
        let menu = gio::Menu::new();
        for (label, action) in [("Sync Now", "app.sync"), ("Edit Labels…", "app.labels"), ("Preferences", "app.preferences"), ("Sign Out…", "app.sign-out"), ("Quit", "app.quit")] { menu.append(Some(label), Some(action)); }
        let side_header = adw::HeaderBar::builder().title_widget(&adw::WindowTitle::new("Halla", "")).build();
        side_header.pack_end(&gtk4::MenuButton::builder().icon_name("open-menu-symbolic").menu_model(&menu).tooltip_text("Menu").build());
        let side = adw::ToolbarView::builder().content(&gtk4::ScrolledWindow::builder().child(&sections).hscrollbar_policy(gtk4::PolicyType::Never).build()).build();
        side.add_top_bar(&side_header);

        // ── notes ──
        let heading = |text: &str| gtk4::Label::builder().label(text).xalign(0.0).margin_start(4).margin_top(6).css_classes(["halla-section"]).build();
        let (pinned, others) = ((heading("PINNED"), Masonry::new()), (heading("OTHERS"), Masonry::new()));
        let grid = gtk4::Box::builder().orientation(gtk4::Orientation::Vertical).spacing(10).margin_top(6).margin_bottom(24).margin_start(16).margin_end(16).valign(gtk4::Align::Start).build();
        for (h, m) in [&pinned, &others] { grid.append(h); grid.append(m); }
        let scroll = gtk4::ScrolledWindow::builder().child(&adw::Clamp::builder().maximum_size(1500).tightening_threshold(1500).child(&grid).build()).hscrollbar_policy(gtk4::PolicyType::Never).vexpand(true).build();
        let empty = adw::StatusPage::new();
        let pages = gtk4::Stack::builder().transition_type(gtk4::StackTransitionType::Crossfade).transition_duration(150).build();
        pages.add_named(&adw::StatusPage::builder().title("Downloading your notes…").child(&adw::Spinner::new()).build(), Some("loading"));
        pages.add_named(&empty, Some("empty"));
        pages.add_named(&scroll, Some("grid"));

        let title = adw::WindowTitle::new("Notes", "");
        let header = adw::HeaderBar::builder().title_widget(&title).build();
        header.pack_start(&gtk4::Button::builder().icon_name("list-add-symbolic").action_name("app.new-note").tooltip_text("New note (Ctrl+N)").build());
        header.pack_start(&gtk4::Button::builder().icon_name("checkbox-checked-symbolic").action_name("app.new-list").tooltip_text("New list (Ctrl+Shift+N)").build());
        let find = gtk4::ToggleButton::builder().icon_name("system-search-symbolic").tooltip_text("Search (Ctrl+F)").build();
        header.pack_end(&find);
        let search = gtk4::SearchEntry::builder().placeholder_text("Search your notes").hexpand(true).build();
        let bar = gtk4::SearchBar::builder().child(&adw::Clamp::builder().maximum_size(500).child(&search).build()).build();
        bar.connect_entry(&search);
        find.bind_property("active", &bar, "search-mode-enabled").bidirectional().sync_create().build();
        let content = adw::ToolbarView::builder().content(&pages).build();
        content.add_top_bar(&header);
        content.add_top_bar(&bar);

        let widget = adw::NavigationSplitView::builder().min_sidebar_width(200.0).max_sidebar_width(280.0).sidebar_width_fraction(0.22)
            .sidebar(&adw::NavigationPage::builder().title("Halla").child(&side).build())
            .content(&adw::NavigationPage::builder().title("Notes").child(&content).build()).show_content(true).build();
        // In a narrow window the sidebar and the notes become two pages.
        let narrow = adw::Breakpoint::new(adw::BreakpointCondition::new_length(adw::BreakpointConditionLengthType::MaxWidth, 700.0, adw::LengthUnit::Sp));
        narrow.add_setter(&widget, "collapsed", Some(&true.to_value()));
        ctx.window.add_breakpoint(narrow);

        let me = Rc::new(Self { widget, ctx: ctx.clone(), sections, shown: RefCell::default(), current: RefCell::new(Section::Notes), rebuilding: Cell::new(false), title, search, pages, empty, pinned, others, scroll, cards: RefCell::default(), status: RefCell::default(), loaded: Cell::new(false) });

        me.sections.connect_row_selected(glib::clone!(#[weak] me, move |_, row| {
            if me.rebuilding.get() { return; }
            let Some(s) = row.and_then(|r| me.shown.borrow().get(r.index() as usize).cloned()) else { return };
            me.current.replace(s);
            me.scroll.vadjustment().set_value(0.0);
            me.refresh();
        }));
        // Also when the selected one is chosen again, which in a narrow window goes back to it.
        me.sections.connect_row_activated(glib::clone!(#[weak] me, move |_, _| me.widget.set_show_content(true)));
        me.search.connect_search_changed(glib::clone!(#[weak] me, move |_| me.refresh()));
        bar.connect_search_mode_enabled_notify(glib::clone!(#[weak] me, move |b| if !b.is_search_mode() { me.search.set_text(""); }));

        ctx.changed.borrow_mut().push(Box::new(glib::clone!(#[weak] me, move || me.refresh())));
        me.actions(&bar, Rc::new(signed_out));
        me.listen();
        me.refresh();
        me
    }

    fn actions(self: &Rc<Self>, bar: &gtk4::SearchBar, signed_out: Rc<dyn Fn()>) {
        let Some(app) = self.ctx.window.application().and_downcast::<adw::Application>() else { return };
        let ctx = &self.ctx;
        // A new note gets the label being looked at.
        let label = |me: &Rc<Self>| if let Section::Label(l) = &*me.current.borrow() { Some(l.id.clone()) } else { None };
        super::action(&app, "new-note", &["<Control>n"], glib::clone!(#[weak(rename_to = me)] self, move || editor::create(&me.ctx, NoteKind::Text, label(&me))));
        super::action(&app, "new-list", &["<Control><Shift>n"], glib::clone!(#[weak(rename_to = me)] self, move || editor::create(&me.ctx, NoteKind::List, label(&me))));
        super::action(&app, "find", &["<Control>f"], glib::clone!(#[weak(rename_to = me)] self, #[weak] bar, move || { me.widget.set_show_content(true); bar.set_search_mode(true); me.search.grab_focus(); }));
        super::action(&app, "sync", &["<Control>r", "F5"], glib::clone!(#[weak] ctx, move || ctx.engine.kick()));
        super::action(&app, "labels", &[], glib::clone!(#[weak] ctx, move || labels::manage(&ctx)));
        super::action(&app, "preferences", &["<Control>comma"], glib::clone!(#[weak] ctx, move || prefs::show(&ctx.window)));
        // The demo has no sign-in, and must never clear the real one. Its menu entry is greyed out.
        if !ctx.engine.is_demo() { super::action(&app, "sign-out", &[], glib::clone!(#[weak] ctx, move || {
            let waiting = ctx.engine.store().pending_count().unwrap_or(0);
            let mut text = "Halla forgets your Google sign-in. The notes already on this computer stay on it.".to_owned();
            if waiting > 0 { text += "\n\nSome changes haven't reached Google yet. They stay here and are sent when you sign in again."; }
            let ask = adw::AlertDialog::new(Some("Sign out?"), Some(&text));
            ask.add_responses(&[("cancel", "Cancel"), ("out", "Sign Out")]);
            ask.set_response_appearance("out", adw::ResponseAppearance::Destructive);
            ask.set_close_response("cancel");
            ask.connect_response(Some("out"), glib::clone!(#[strong] signed_out, move |_, _| {
                let signed_out = signed_out.clone();
                glib::spawn_future_local(async move {
                    match crate::rt::run(halla_core::keyring::clear()).await { Ok(()) => signed_out(), Err(e) => tracing::error!("signing out: {e}") }
                });
            }));
            ask.present(Some(&ctx.window));
        })); }
        // Send what is still waiting before quitting.
        app.connect_shutdown(glib::clone!(#[weak] ctx, move |_| ctx.engine.finish()));
    }

    fn listen(self: &Rc<Self>) {
        let events = self.ctx.engine.events.clone();
        let me = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            while let Ok(event) = events.recv().await {
                let Some(me) = me.upgrade() else { return };
                if event == Event::Changed { me.ctx.redraw(); continue; }
                // Looking for news happens all the time; only say so when it matters.
                if event == Event::Syncing && me.loaded.get() && me.ctx.engine.store().pending_count().unwrap_or(0) == 0 { continue; }
                let status = match &event {
                    Event::Syncing => "Syncing…",
                    Event::Synced { .. } | Event::Changed => "",
                    Event::Offline(_) => "Offline · changes are saved here",
                    Event::SignedOut => "Google ended the sign-in · sign out and in again",
                };
                me.status.replace(status.into());
                if !matches!(event, Event::Syncing) { me.loaded.set(true); }
                if matches!(event, Event::Synced { changed: true }) { me.ctx.redraw(); } else { me.refresh_state(); }
            }
        });
    }

    fn refresh_sections(&self, all: &[Label]) {
        let mut sections = vec![Section::Notes];
        sections.extend(all.iter().cloned().map(Section::Label));
        sections.extend([Section::Archive, Section::Trash]);
        // Follow a renamed label, and leave a deleted one.
        let current = match &*self.current.borrow() {
            Section::Label(l) => all.iter().find(|x| x.id == l.id).cloned().map_or(Section::Notes, Section::Label),
            s => s.clone(),
        };
        self.current.replace(current.clone());
        if *self.shown.borrow() != sections {
            self.rebuilding.set(true);
            self.sections.remove_all();
            for s in &sections {
                let row = gtk4::Box::builder().spacing(12).build();
                row.append(&gtk4::Image::from_icon_name(s.icon()));
                row.append(&gtk4::Label::builder().label(s.title()).xalign(0.0).ellipsize(gtk4::pango::EllipsizeMode::End).build());
                let row = gtk4::ListBoxRow::builder().child(&row).build();
                row.update_property(&[gtk4::accessible::Property::Label(s.title())]);
                self.sections.append(&row);
            }
            self.shown.replace(sections);
            self.rebuilding.set(false);
        }
        let index = self.shown.borrow().iter().position(|s| *s == current).unwrap_or(0);
        if self.sections.selected_row().map(|r| r.index()) != Some(index as i32) {
            self.rebuilding.set(true);
            self.sections.select_row(self.sections.row_at_index(index as i32).as_ref());
            self.rebuilding.set(false);
        }
    }

    fn refresh(&self) {
        let (notes, labels) = {
            let store = self.ctx.engine.store();
            (store.notes(), store.labels())
        };
        let (notes, labels) = match (notes, labels) { (Ok(n), Ok(l)) => (n, l), (Err(e), _) | (_, Err(e)) => { tracing::error!("reading notes: {e}"); return; } };
        self.refresh_sections(&labels);
        let words: Vec<String> = self.search.text().to_lowercase().split_whitespace().map(str::to_owned).collect();
        let section = self.current.borrow().clone();
        // Searching covers everything but the trash, unless that's where you are.
        let visible: Vec<Note> = notes.into_iter().filter(|n| if words.is_empty() { section.holds(n) } else { n.trashed == (section == Section::Trash) && matches(n, &words) }).collect();

        let mut old = self.cards.take();
        let mut cards = HashMap::with_capacity(visible.len());
        let (mut pinned, mut others) = (Vec::new(), Vec::new());
        for n in visible {
            // Whether it's been uploaded doesn't show on a card, so it needn't be rebuilt for it.
            let n = Note { pending: false, ..n };
            let w = match old.remove(&n.id) { Some((before, w)) if before == n => w, _ => card::card(&self.ctx, &n).upcast() };
            if n.pinned && section != Section::Trash { pinned.push(w.clone()); } else { others.push(w.clone()); }
            cards.insert(n.id.clone(), (n, w));
        }
        self.pinned.0.set_visible(!pinned.is_empty());
        self.pinned.1.set_visible(!pinned.is_empty());
        self.others.0.set_visible(!pinned.is_empty() && !others.is_empty());
        self.pinned.1.set_cards(&pinned);
        self.others.1.set_cards(&others);
        self.cards.replace(cards);
        self.title.set_title(if words.is_empty() { section.title() } else { "Search" });
        self.refresh_state();
    }

    fn refresh_state(&self) {
        self.title.set_subtitle(&self.status.borrow());
        let searching = !self.search.text().trim().is_empty();
        let page = if !self.cards.borrow().is_empty() { "grid" } else if !self.loaded.get() { "loading" } else { "empty" };
        let (icon, title, text) = match &*self.current.borrow() {
            _ if searching => ("system-search-symbolic", "No matching notes", ""),
            Section::Notes => ("document-edit-symbolic", "No notes yet", "Press Ctrl+N to write one."),
            Section::Label(_) => ("user-bookmarks-symbolic", "No notes with this label", ""),
            Section::Archive => ("folder-symbolic", "Nothing archived", ""),
            Section::Trash => ("user-trash-symbolic", "The trash is empty", "Google deletes trashed notes after seven days."),
        };
        self.empty.set_icon_name(Some(icon));
        self.empty.set_title(title);
        self.empty.set_description(Some(text));
        self.pages.set_visible_child_name(page);
    }
}
