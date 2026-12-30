//! `halla selftest`: try every kind of edit on the real service. Two independent in-memory
//! devices are used, so a check only passes if the change comes back from Google.
use anyhow::{Result, bail};
use halla_core::{Credentials, KeepClient, Label, Note, Store, client::Remote, format::{BOLD, ITALIC, Rich, UNDERLINE, heading_attr}, sync};
use std::sync::Mutex;

struct Bench<R> { client_a: R, client_b: R, a: Mutex<Store>, b: Mutex<Store>, failed: usize }

impl<R: Remote> Bench<R> {
    /// Make an edit on device A and see whether device B then has it.
    async fn check(&mut self, what: &str, edit: impl FnOnce(&mut Store) -> halla_core::Result<()>, ok: impl FnOnce(&Store) -> bool) {
        let result = async {
            edit(&mut self.a.lock().unwrap())?;
            sync(&self.client_a, &self.a).await?;
            sync(&self.client_b, &self.b).await
        }.await;
        let verdict = match result {
            Err(e) => Err(e.to_string()),
            Ok(_) if ok(&self.b.lock().unwrap()) => Ok(()),
            Ok(_) => Err("the change didn't come back from Google".into()),
        };
        match verdict {
            Ok(()) => println!("  ok      {what}"),
            Err(e) => { self.failed += 1; println!("  FAILED  {what}: {e}"); }
        }
    }
}

/// Everything in the account, to see that nothing else changed.
fn contents(store: &Mutex<Store>) -> Result<(Vec<Note>, Vec<Label>)> {
    let s = store.lock().unwrap();
    Ok((s.notes()?, s.labels()?))
}

pub async fn run(credentials: Credentials) -> Result<()> {
    run_on(KeepClient::new(credentials.clone())?, KeepClient::new(credentials)?).await
}

async fn run_on<R: Remote>(client_a: R, client_b: R) -> Result<()> {
    let mut t = Bench { client_a, client_b, a: Mutex::new(Store::in_memory()?), b: Mutex::new(Store::in_memory()?), failed: 0 };
    println!("Downloading the account twice…");
    sync(&t.client_a, &t.a).await?;
    sync(&t.client_b, &t.b).await?;
    let before = contents(&t.b)?;
    println!("  ok      sign-in and download: {} notes, {} labels", before.0.len(), before.1.len());

    // Unique, so nothing of the user's can be mistaken for ours when cleaning up.
    let tag = format!("Halla selftest {}", halla_core::wire::node_id());
    let (note, list, milk, soy, label) = {
        let mut s = t.a.lock().unwrap();
        let note = s.create_note(&tag, "First line\nSecond line")?;
        let list = s.create_list(&tag, &["Milk", "Bread"])?;
        let milk = s.note(&list)?.items[0].id.clone();
        let soy = s.add_item(&list, "Soy", Some(&milk))?;
        let label = s.create_label(&tag)?;
        (note, list, milk, soy, label)
    };
    let get = |s: &Store, id: &str, f: &dyn Fn(&Note) -> bool| s.note(id).is_ok_and(|n| f(&n));
    let item = |n: &Note, id: &str| n.items.iter().find(|i| i.id == id).cloned();

    t.check("create a note", |_| Ok(()), |s| get(s, &note, &|n| n.title == tag && n.text == "First line\nSecond line")).await;
    t.check("create a list with an indented item", |_| Ok(()), |s| get(s, &list, &|n| n.items.iter().map(|i| i.text.as_str()).eq(["Milk", "Soy", "Bread"]) && item(n, &soy).is_some_and(|i| i.parent.as_ref() == Some(&milk)))).await;
    t.check("edit text", |s| s.set_text(&note, "Räksmörgås 🦐"), |s| get(s, &note, &|n| n.text == "Räksmörgås 🦐")).await;
    // Formatting is compared the same way: device B only knows what Google sent it.
    let (h1, h2) = (heading_attr(1), heading_attr(2));
    let styled = |parts: &[(&str, u8)]| { let text: String = parts.iter().map(|(t, _)| *t).collect(); let mut a: Vec<u8> = parts.iter().flat_map(|(t, a)| t.chars().map(|_| *a)).collect(); a.push(h2); Rich::new(&text, &a) };
    let shows = |s: &Store, r: &Rich| s.note(&note).is_ok_and(|n| n.text == r.text && n.format == r.visible());
    let first = styled(&[("Big", 0), ("\n", h1), ("🦐 ", 0), ("bold", BOLD), (" ", 0), ("both", BOLD | ITALIC), (" ", 0), ("under", UNDERLINE), ("\nLast", 0)]);
    t.check("format text", |s| s.set_body(&note, &first.text, &first.attrs), |s| shows(s, &first)).await;
    let line = styled(&[("Big", 0), ("\n", h1), ("New line\n🦐 ", 0), ("bold", BOLD), (" ", 0), ("both", BOLD | ITALIC), (" ", 0), ("under", UNDERLINE), ("\nLast", 0)]);
    t.check("add a line below a heading", |s| s.set_body(&note, &line.text, &line.attrs), |s| shows(s, &line)).await;
    let typed = styled(&[("Big", 0), ("\n", h1), ("New line\n🦐 ", 0), ("boXld", BOLD), (" ", 0), ("both", BOLD | ITALIC), (" ", 0), ("under", UNDERLINE), ("\nLast", 0)]);
    t.check("type inside bold text", |s| s.set_text(&note, &typed.text), |s| shows(s, &typed)).await;
    let title_kept = |s: &Store| get(s, &note, &|n| n.title == tag && n.color == "DEFAULT" && !n.pinned);
    t.check("formatting leaves the rest of the note alone", |_| Ok(()), title_kept).await;
    t.check("clear formatting", |s| s.set_body(&note, &typed.text, &[]), |s| get(s, &note, &|n| n.text == typed.text && n.format.is_empty())).await;
    t.check("format again and restyle", |s| s.set_body(&note, &first.text, &first.attrs), |s| shows(s, &first)).await;
    t.check("clear text", |s| s.set_text(&note, ""), |s| get(s, &note, &|n| n.text.is_empty())).await;
    t.check("edit title", |s| s.set_title(&note, &format!("{tag} edited")), |s| get(s, &note, &|n| n.title.ends_with("edited"))).await;
    t.check("change colour", |s| s.set_color(&note, "TEAL"), |s| get(s, &note, &|n| n.color == "TEAL")).await;
    t.check("pin", |s| s.set_pinned(&note, true), |s| get(s, &note, &|n| n.pinned)).await;
    t.check("archive a pinned note", |s| s.set_archived(&note, true), |s| get(s, &note, &|n| n.archived && !n.pinned)).await;
    t.check("unarchive", |s| s.set_archived(&note, false), |s| get(s, &note, &|n| !n.archived)).await;
    t.check("add a label", |s| s.set_label(&note, &label, true), |s| get(s, &note, &|n| n.labels.iter().any(|l| l.id == label))).await;
    t.check("remove a label", |s| s.set_label(&note, &label, false), |s| get(s, &note, &|n| n.labels.is_empty())).await;
    t.check("rename a label", |s| s.rename_label(&label, &format!("{tag} 2")), |s| s.labels().is_ok_and(|l| l.iter().any(|l| l.id == label && l.name.ends_with(" 2")))).await;
    t.check("check an item and those under it", |s| s.set_checked(&list, &milk, true), |s| get(s, &list, &|n| item(n, &milk).is_some_and(|i| i.checked) && item(n, &soy).is_some_and(|i| i.checked))).await;
    t.check("uncheck an indented item", |s| s.set_checked(&list, &soy, false), |s| get(s, &list, &|n| n.items.iter().all(|i| !i.checked))).await;
    t.check("move an item out", |s| s.set_item_parent(&list, &soy, None), |s| get(s, &list, &|n| item(n, &soy).is_some_and(|i| i.parent.is_none()))).await;
    t.check("delete an item", |s| s.delete_item(&list, &soy), |s| get(s, &list, &|n| item(n, &soy).is_none())).await;
    t.check("move to trash", |s| s.set_trashed(&list, true), |s| get(s, &list, &|n| n.trashed)).await;
    t.check("restore from trash", |s| s.set_trashed(&list, false), |s| get(s, &list, &|n| !n.trashed)).await;
    t.check("delete a label", |s| s.delete_label(&label), |s| s.labels().is_ok_and(|l| l.iter().all(|l| l.id != label))).await;
    t.check("delete notes for good", |s| { s.delete_note(&note)?; s.delete_note(&list) }, |s| s.note(&note).is_err() && s.note(&list).is_err()).await;

    // Compared from a fresh download, so it's what Google has and not what either device believes.
    let fresh = Mutex::new(Store::in_memory()?);
    sync(&t.client_b, &fresh).await?;
    let mut after = contents(&fresh)?;
    after.0.retain(|n| !n.title.starts_with(&tag));
    after.1.retain(|l| !l.name.starts_with(&tag));
    if after == before { println!("  ok      everything else in the account is unchanged"); }
    else {
        t.failed += 1;
        let changed = before.0.iter().filter(|n| !after.0.contains(n)).count();
        let labels = before.1.iter().filter(|l| !after.1.contains(l)).count();
        println!("  FAILED  other content changed meanwhile: {changed} of {} notes, {labels} of {} labels. Did you edit something elsewhere?", before.0.len(), before.1.len());
    }

    let left = fresh.lock().unwrap().notes()?.iter().filter(|n| n.title.starts_with(&tag)).count();
    if left > 0 { println!("\n{left} test notes are still in Keep. Their titles start with \"Halla selftest\"; delete them there."); }
    if t.failed > 0 { bail!("{} checks failed", t.failed); }
    println!("\nEverything works.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use halla_core::{client::Upload, fake::Fake};

    struct Shared<'a>(&'a Fake);
    impl Remote for Shared<'_> {
        async fn changes(&self, upload: Upload) -> halla_core::Result<serde_json::Value> { self.0.changes(upload).await }
    }

    #[tokio::test]
    async fn passes_on_a_working_server_and_leaves_other_notes_alone() {
        let fake = Fake::default();
        let mine = Mutex::new(Store::in_memory().unwrap());
        {
            let mut s = mine.lock().unwrap();
            let id = s.create_note("Mine", "Text").unwrap();
            let label = s.create_label("Home").unwrap();
            s.set_label(&id, &label, true).unwrap();
        }
        sync(&fake, &mine).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(20), run_on(Shared(&fake), Shared(&fake))).await.expect("hung").unwrap();
    }
}
