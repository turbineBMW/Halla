//! The window. All of it lives on the GTK thread; syncing runs in `engine`.
mod card;
mod editor;
mod labels;
mod masonry;
mod notes;
mod prefs;
mod rich;

use crate::engine::{Engine, Watching};
use adw::prelude::*;
use gtk4::{gio, glib};
use halla_core::{KeepClient, Store};
use std::{cell::RefCell, rc::Rc, sync::Arc};

/// What every part of the interface needs: the notes, and a way to say something changed.
pub struct Context {
    pub engine: Engine,
    pub window: adw::ApplicationWindow,
    toast: adw::ToastOverlay,
    changed: RefCell<Vec<Box<dyn Fn()>>>,
}

impl Context {
    /// Edit the store, redraw, and have it synced.
    pub fn edit<T>(&self, f: impl FnOnce(&mut Store) -> halla_core::Result<T>) -> Option<T> {
        let result = f(&mut self.engine.store());
        match result {
            Ok(v) => { self.engine.kick(); self.redraw(); Some(v) }
            Err(e) => {
                tracing::error!("edit: {e}");
                self.toast.add_toast(adw::Toast::new("That change couldn't be saved"));
                None
            }
        }
    }

    pub fn redraw(&self) {
        for f in self.changed.borrow().iter() { f(); }
        editor::refresh();
    }

    fn undo_toast(self: &Rc<Self>, title: &str, undo: impl Fn(&Rc<Self>) + 'static) {
        let toast = adw::Toast::builder().title(title).button_label("Undo").build();
        toast.connect_button_clicked(glib::clone!(#[weak(rename_to = me)] self, move |_| undo(&me)));
        self.toast.add_toast(toast);
    }

    pub fn archive(self: &Rc<Self>, id: &str, on: bool) {
        let was_pinned = self.engine.store().note(id).is_ok_and(|n| n.pinned);
        self.edit(|s| s.set_archived(id, on));
        let id = id.to_owned();
        self.undo_toast(if on { "Note archived" } else { "Note unarchived" }, move |c| {
            c.edit(|s| { s.set_archived(&id, !on)?; if was_pinned { s.set_pinned(&id, true)?; } Ok(()) });
        });
    }

    pub fn trash(self: &Rc<Self>, id: &str) {
        self.edit(|s| s.set_trashed(id, true));
        let id = id.to_owned();
        self.undo_toast("Note moved to trash", move |c| { c.edit(|s| s.set_trashed(&id, false)); });
    }

    pub fn restore(self: &Rc<Self>, id: &str) {
        self.edit(|s| s.set_trashed(id, false));
        self.toast.add_toast(adw::Toast::new("Note restored"));
    }

    pub fn delete_forever(self: &Rc<Self>, id: &str) {
        let ask = adw::AlertDialog::new(Some("Delete this note forever?"), Some("It's removed from Google Keep on all your devices. This can't be undone."));
        ask.add_responses(&[("cancel", "Cancel"), ("delete", "Delete")]);
        ask.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        ask.set_close_response("cancel");
        let id = id.to_owned();
        ask.connect_response(Some("delete"), glib::clone!(#[weak(rename_to = me)] self, move |_, _| { me.edit(|s| s.delete_note(&id)); }));
        ask.present(Some(&self.window));
    }
}

thread_local! {
    /// The signed-in view. Dropping it also stops its syncing.
    static VIEW: RefCell<Option<Rc<notes::NotesView>>> = const { RefCell::new(None) };
}

pub fn action(app: &adw::Application, name: &str, keys: &[&str], f: impl Fn() + 'static) {
    let a = gio::SimpleAction::new(name, None);
    a.connect_activate(move |_, _| f());
    app.add_action(&a);
    app.set_accels_for_action(&format!("app.{name}"), keys);
}

/// `demo` runs on made-up notes with a stand-in for Google.
pub fn build(app: &adw::Application, demo: bool) {
    let css = gtk4::CssProvider::new();
    css.connect_parsing_error(|_, section, e| tracing::warn!("style.css line {}: {e}", section.start_location().lines() + 1));
    css.load_from_string(include_str!("style.css"));
    gtk4::style_context_add_provider_for_display(&gtk4::gdk::Display::default().expect("a display"), &css, gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION);

    let window = adw::ApplicationWindow::builder().application(app).title("Halla").default_width(1100).default_height(760).width_request(360).height_request(300).build();
    let stack = gtk4::Stack::builder().transition_type(gtk4::StackTransitionType::Crossfade).css_classes(["halla-root"]).build();
    window.set_content(Some(&stack));
    crate::sidebar::sync(&window);
    // Closing with a note open keeps what was just typed.
    window.connect_close_request(|_| { editor::save_open(); glib::Propagation::Proceed });
    window.present();

    if demo {
        let (remote, store) = crate::demo::account();
        return show_notes(&window, &stack, Engine::start(Arc::new(remote), None, store));
    }
    show_page(&stack, &adw::StatusPage::builder().title("Opening your notes…").child(&adw::Spinner::new()).build());
    glib::spawn_future_local(glib::clone!(#[weak] window, #[weak] stack, async move {
        // The keyring may ask for its password first.
        match crate::rt::run(halla_core::keyring::load()).await {
            Ok(Some(c)) => open_account(&window, &stack, c),
            Ok(None) => show_login(&window, &stack),
            Err(e) => {
                let p = adw::StatusPage::builder().icon_name("dialog-password-symbolic").title("Can't read the sign-in").description(glib::markup_escape_text(&e.to_string())).build();
                show_page(&stack, &p);
            }
        }
    }));
}

/// Replace whatever is shown. The old page goes once the fade is over.
fn show_page(stack: &gtk4::Stack, page: &impl IsA<gtk4::Widget>) {
    let old = stack.visible_child();
    stack.add_child(page);
    stack.set_visible_child(page);
    if let Some(old) = old {
        glib::timeout_add_local_once(std::time::Duration::from_millis(400), glib::clone!(#[weak] stack, move || stack.remove(&old)));
    }
}

fn show_login(window: &adw::ApplicationWindow, stack: &gtk4::Stack) {
    let page = crate::login::page(glib::clone!(#[weak] window, #[weak] stack, move |c| open_account(&window, &stack, c)));
    show_page(stack, &page);
    // Not from inside the view's own callback.
    glib::idle_add_local_once(|| drop(VIEW.take()));
}

fn open_account(window: &adw::ApplicationWindow, stack: &gtk4::Stack, credentials: halla_core::Credentials) {
    let opened = crate::open_store(&credentials.email).and_then(|store| Ok((Arc::new(KeepClient::new(credentials)?), store)));
    match opened {
        Ok((client, store)) => show_notes(window, stack, Engine::start(client.clone(), Some(client), store)),
        Err(e) => show_page(stack, &adw::StatusPage::builder().icon_name("dialog-error-symbolic").title("Can't open your notes").description(glib::markup_escape_text(&format!("{e:#}"))).build()),
    }
}

fn show_notes(window: &adw::ApplicationWindow, stack: &gtk4::Stack, engine: Engine) {
    let toast = adw::ToastOverlay::new();
    let ctx = Rc::new(Context { engine, window: window.clone(), toast: toast.clone(), changed: RefCell::default() });
    let watch = glib::clone!(#[weak] ctx, move |w: &adw::ApplicationWindow| ctx.engine.watching(if w.is_active() { Watching::Active } else if w.is_suspended() { Watching::Hidden } else { Watching::Visible }));
    watch(window);
    window.connect_is_active_notify(watch.clone());
    window.connect_suspended_notify(watch);
    let view = notes::NotesView::new(&ctx, glib::clone!(#[weak] window, #[weak] stack, move || show_login(&window, &stack)));
    toast.set_child(Some(&view.widget));
    show_page(stack, &toast);
    VIEW.replace(Some(view));
}
