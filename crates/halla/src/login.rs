//! Google sign-in in a WebView. The page leaves an `oauth_token` cookie, which is traded for the
//! token Halla keeps in the keyring. The WebView's session is in memory only, so nothing else of
//! the sign-in stays behind.
use adw::prelude::*;
use gtk4::{gio, glib};
use halla_core::{Credentials, auth, keyring};
use std::{cell::{Cell, RefCell}, rc::Rc, time::Duration};
use webkit6::prelude::*;

const USER_AGENT: &str = "Mozilla/5.0 (Linux; Android 14) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/146.0.0.0 Safari/537.36";

/// `halla login`: a window that closes when done.
pub fn run() -> anyhow::Result<()> {
    let app = adw::Application::builder().application_id("dev.turbinebmw.Halla.Login").build();
    let result: Rc<RefCell<Option<Credentials>>> = Rc::default();
    let out = result.clone();
    app.connect_activate(move |app| {
        let win = adw::ApplicationWindow::builder().application(app).title("Halla").default_width(520).default_height(720).build();
        let (w, out) = (win.downgrade(), out.clone());
        win.set_content(Some(&page(move |c| {
            *out.borrow_mut() = Some(c);
            if let Some(w) = w.upgrade() { w.close(); }
        })));
        win.present();
    });
    app.run_with_args::<&str>(&[]);
    let c = result.take().ok_or_else(|| anyhow::anyhow!("sign-in was cancelled"))?;
    println!("Signed in as {}. The sign-in is stored in your system keyring.", c.email);
    Ok(())
}

/// Asks for the address, shows Google's page, and calls `done` once the credentials are saved.
pub fn page(done: impl Fn(Credentials) + 'static) -> adw::NavigationView {
    let nav = adw::NavigationView::new();
    let email = adw::EntryRow::builder().title("Google account").input_purpose(gtk4::InputPurpose::Email).activates_default(true).build();
    let next = gtk4::Button::builder().label("Continue").css_classes(["pill", "suggested-action"]).halign(gtk4::Align::Center).sensitive(false).build();
    let list = gtk4::ListBox::builder().css_classes(["boxed-list"]).selection_mode(gtk4::SelectionMode::None).build();
    list.append(&email);
    let content = gtk4::Box::builder().orientation(gtk4::Orientation::Vertical).spacing(24).build();
    content.append(&list);
    content.append(&next);
    let clamp = adw::Clamp::builder().maximum_size(360).child(&content).build();
    let start = adw::StatusPage::builder().title("Welcome to Halla").description("Sign in on Google's own page. Halla never sees your password.").child(&clamp).build();
    nav.add(&nav_page("Sign in", &start));

    email.connect_changed(glib::clone!(#[weak] next, move |e| next.set_sensitive(e.text().contains('@'))));
    email.connect_entry_activated(glib::clone!(#[weak] next, move |_| if next.is_sensitive() { next.emit_clicked(); }));
    let done = Rc::new(done);
    next.connect_clicked(glib::clone!(#[weak] nav, move |_| show_google(&nav, email.text().trim().to_owned(), done.clone())));
    nav
}

fn nav_page(title: &str, child: &impl IsA<gtk4::Widget>) -> adw::NavigationPage {
    let view = adw::ToolbarView::builder().content(child).build();
    view.add_top_bar(&adw::HeaderBar::new());
    adw::NavigationPage::builder().title(title).child(&view).build()
}

fn show_google(nav: &adw::NavigationView, email: String, done: Rc<impl Fn(Credentials) + 'static>) {
    let web = webkit6::WebView::builder().network_session(&webkit6::NetworkSession::new_ephemeral()).vexpand(true).build();
    if let Some(s) = WebViewExt::settings(&web) { s.set_user_agent(Some(USER_AGENT)); }
    nav.push(&nav_page("Sign in to Google", &web));
    web.load_uri(auth::SIGN_IN_URL);

    // After "I agree" the page waits forever for a phone to take over, so watch for the cookie.
    let busy = Rc::new(Cell::new(false));
    let weak = web.downgrade();
    let nav = nav.downgrade();
    glib::timeout_add_local(Duration::from_millis(500), move || {
        let (Some(web), Some(nav)) = (weak.upgrade(), nav.upgrade()) else { return glib::ControlFlow::Break };
        // Going back or closing the window ends the attempt.
        if web.root().is_none() { return glib::ControlFlow::Break; }
        if busy.replace(true) { return glib::ControlFlow::Continue; }
        let Some(cookies) = web.network_session().and_then(|s| s.cookie_manager()) else { return glib::ControlFlow::Break };
        let (busy, email, done) = (busy.clone(), email.clone(), done.clone());
        cookies.cookies(auth::SIGN_IN_URL, gio::Cancellable::NONE, move |found| {
            let token = found.ok().and_then(|mut c| c.iter_mut().find_map(|c| if c.name()? == auth::SIGN_IN_COOKIE { c.value() } else { None }));
            match token.filter(|t| !t.is_empty()) {
                // `busy` stays set, so the cookie is only used once. Leave WebKit's callback
                // before touching its widgets.
                Some(token) => { glib::idle_add_local_once(move || finish(&nav, email, token.into(), done)); }
                None => busy.set(false),
            }
        });
        glib::ControlFlow::Continue
    });
}

fn finish(nav: &adw::NavigationView, email: String, cookie: String, done: Rc<impl Fn(Credentials) + 'static>) {
    let status = adw::StatusPage::builder().title("Signing in…").child(&adw::Spinner::new()).build();
    let page = nav_page("Signing in", &status);
    let start = nav.navigation_stack().item(0).and_downcast::<adw::NavigationPage>().expect("the first page");
    // Replacing the stack also takes the WebView down.
    nav.replace(&[start, page]);
    glib::spawn_future_local(async move {
        let result = crate::rt::run(async move {
            let c = auth::exchange(auth::AUTH_URL, &email, &cookie).await?;
            keyring::save(&c).await?;
            Ok::<_, halla_core::Error>(c)
        }).await;
        match result {
            Ok(c) => done(c),
            Err(e) => {
                status.set_title("Couldn't sign in");
                status.set_description(Some(&glib::markup_escape_text(&e.to_string())));
                status.set_child(None::<&gtk4::Widget>);
            }
        }
    });
}
