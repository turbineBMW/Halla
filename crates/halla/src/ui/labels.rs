//! Labels: choosing them for a note, and renaming or deleting them.
use super::Context;
use adw::prelude::*;
use gtk4::glib;
use std::rc::Rc;

/// The popover for ticking a note's labels.
pub fn picker(ctx: &Rc<Context>, note: impl Fn() -> Option<String> + 'static) -> gtk4::Popover {
    let list = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    let scroll = gtk4::ScrolledWindow::builder().child(&list).hscrollbar_policy(gtk4::PolicyType::Never).propagate_natural_height(true).max_content_height(260).build();
    let new = gtk4::Entry::builder().placeholder_text("New label").secondary_icon_name("list-add-symbolic").build();
    let content = gtk4::Box::builder().orientation(gtk4::Orientation::Vertical).spacing(8).width_request(200).build();
    content.append(&scroll);
    content.append(&new);
    let popover = gtk4::Popover::builder().child(&content).build();
    let note = Rc::new(note);
    let fill = Rc::new(glib::clone!(#[weak] ctx, #[weak] list, #[strong] note, move || {
        while let Some(c) = list.first_child() { list.remove(&c); }
        let Some(id) = note() else { return };
        let labels = ctx.engine.store().labels().unwrap_or_default();
        let on = ctx.engine.store().note(&id).map(|n| n.labels).unwrap_or_default();
        for l in labels {
            let check = gtk4::CheckButton::builder().label(&l.name).active(on.contains(&l)).build();
            check.connect_toggled(glib::clone!(#[weak] ctx, #[strong] id, move |c| { ctx.edit(|s| s.set_label(&id, &l.id, c.is_active())); }));
            list.append(&check);
        }
    }));
    popover.connect_show(glib::clone!(#[strong] fill, move |_| fill()));
    let add = Rc::new(glib::clone!(#[weak] ctx, #[weak] new, move || {
        let name = new.text().trim().to_owned();
        let Some(id) = note().filter(|_| !name.is_empty()) else { return };
        ctx.edit(|s| { let l = s.create_label(&name)?; s.set_label(&id, &l, true) });
        new.set_text("");
        fill();
    }));
    new.connect_activate(glib::clone!(#[strong] add, move |_| add()));
    new.connect_icon_release(move |_, _| add());
    popover
}

/// The dialog for managing all labels.
pub fn manage(ctx: &Rc<Context>) {
    let page = adw::PreferencesPage::new();
    let group = adw::PreferencesGroup::new();
    let new = adw::EntryRow::builder().title("New label").show_apply_button(true).build();
    group.add(&new);
    page.add(&group);
    let add_row = Rc::new(glib::clone!(#[weak] ctx, #[weak] group, move |l: halla_core::Label| {
        let row = adw::EntryRow::builder().title("Label").text(&l.name).show_apply_button(true).build();
        let id = l.id.clone();
        row.connect_apply(glib::clone!(#[weak] ctx, move |r| {
            let name = r.text().trim().to_owned();
            if name.is_empty() { return; }
            let taken = ctx.engine.store().labels().unwrap_or_default().iter().any(|l| l.id != id && l.name.to_lowercase() == name.to_lowercase());
            r.set_title(if taken { "Another label has this name" } else { "Label" });
            if taken { r.add_css_class("error"); } else { r.remove_css_class("error"); ctx.edit(|s| s.rename_label(&id, &name)); }
        }));
        let delete = gtk4::Button::builder().icon_name("user-trash-symbolic").tooltip_text("Delete label").valign(gtk4::Align::Center).css_classes(["flat"]).build();
        delete.connect_clicked(glib::clone!(#[weak] ctx, #[weak] group, #[weak] row, move |b| {
            let ask = adw::AlertDialog::new(Some("Delete this label?"), Some("Notes that have it are kept."));
            ask.add_responses(&[("cancel", "Cancel"), ("delete", "Delete")]);
            ask.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
            ask.set_close_response("cancel");
            let id = l.id.clone();
            ask.connect_response(Some("delete"), move |_, _| if ctx.edit(|s| s.delete_label(&id)).is_some() { group.remove(&row); });
            ask.present(Some(b));
        }));
        row.add_suffix(&delete);
        group.add(&row);
    }));
    let labels = ctx.engine.store().labels().unwrap_or_default();
    for l in labels { add_row(l); }
    new.connect_apply(glib::clone!(#[weak] ctx, move |r| {
        let name = r.text().trim().to_owned();
        let known = ctx.engine.store().labels().unwrap_or_default();
        r.set_text("");
        if name.is_empty() || known.iter().any(|l| l.name.to_lowercase() == name.to_lowercase()) { return; }
        if let Some(id) = ctx.edit(|s| s.create_label(&name)) { add_row(halla_core::Label { id, name }); }
    }));
    let view = adw::ToolbarView::builder().content(&page).build();
    view.add_top_bar(&adw::HeaderBar::new());
    adw::Dialog::builder().title("Edit Labels").child(&view).content_width(420).content_height(480).build().present(Some(&ctx.window));
}
