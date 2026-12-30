//! The preferences dialog, laid out like Bubo's.
use crate::settings;
use adw::prelude::*;
use gtk4::glib;

pub fn show(window: &adw::ApplicationWindow) {
    let now = settings::shared().borrow().clone();
    let appearance = adw::PreferencesGroup::builder().title("Appearance").build();
    let follow = adw::SwitchRow::builder().title("Follow Omarchy theme").active(now.follow_omarchy_theme).visible(crate::omarchy::detected())
        .subtitle(crate::omarchy::theme_name().map_or("Match the desktop colors".into(), |n| format!("Match the desktop colors · {}", glib::markup_escape_text(&n)))).build();
    follow.connect_active_notify(|row| {
        settings::update(|s| s.follow_omarchy_theme = row.is_active());
        crate::omarchy::set_follow(row.is_active());
    });
    let transparent = adw::SwitchRow::builder().title("Transparent sidebar").subtitle("Show the desktop behind the sidebar").active(now.transparent_sidebar).build();
    let scale = gtk4::Scale::with_range(gtk4::Orientation::Horizontal, 0.0, 1.0, 0.05);
    scale.set_value(now.sidebar_opacity.into());
    scale.set_draw_value(true);
    scale.set_value_pos(gtk4::PositionType::Left);
    scale.set_hexpand(true);
    scale.set_width_request(160);
    scale.set_valign(gtk4::Align::Center);
    scale.set_format_value_func(|_, v| format!("{}%", (v * 100.0).round()));
    let opacity = adw::ActionRow::builder().title("Sidebar opacity").activatable_widget(&scale).build();
    opacity.add_suffix(&scale);
    transparent.bind_property("active", &opacity, "sensitive").sync_create().build();
    transparent.connect_active_notify(|row| {
        settings::update(|s| s.transparent_sidebar = row.is_active());
        crate::sidebar::apply();
    });
    scale.connect_value_changed(|scale| {
        settings::update(|s| s.sidebar_opacity = ((scale.value() * 100.0).round() / 100.0) as f32);
        crate::sidebar::apply();
    });
    appearance.add(&follow);
    appearance.add(&transparent);
    appearance.add(&opacity);

    let writing = adw::PreferencesGroup::builder().title("Writing").build();
    let spell = adw::SwitchRow::builder().title("Check spelling").subtitle("Underline misspelled words in text notes").active(now.spell_check).build();
    spell.connect_active_notify(|row| settings::update(|s| s.spell_check = row.is_active()));
    writing.add(&spell);

    let page = adw::PreferencesPage::new();
    page.add(&appearance);
    page.add(&writing);
    let dialog = adw::PreferencesDialog::new();
    dialog.add(&page);
    dialog.present(Some(window));
}
