//! The formatted body of a text note: bold, italic, underline and headings on a text view, the
//! buttons and keys for them, and undo. GTK's own undo forgets formatting, so it isn't used.
use adw::prelude::*;
use gtk4::{gdk, glib, pango};
use halla_core::format::{BOLD, ITALIC, Rich, UNDERLINE, heading, heading_attr};
use std::{cell::{Cell, RefCell}, rc::Rc, time::{Duration, Instant}};

/// Changes closer together than this are undone together.
const GROUP: Duration = Duration::from_millis(800);
const UNDO_STEPS: usize = 200;

#[derive(Clone, PartialEq)]
struct State { rich: Rich, cursor: i32 }

pub struct Body {
    pub view: sourceview5::View,
    pub bar: gtk4::Box,
    buffer: gtk4::TextBuffer,
    inline: [(u8, gtk4::TextTag, gtk4::ToggleButton); 3],
    headings: [(gtk4::TextTag, gtk4::ToggleButton); 2],
    /// Bold, italic and underline for what is typed next.
    typing: Cell<u8>,
    /// The last line's heading level; other lines have a tag on their line break to remember it.
    end: Cell<u8>,
    /// While an insertion runs: where it starts and the level of its line.
    inserting: Cell<Option<(i32, u8)>>,
    /// Set while the text is replaced by the program.
    busy: Cell<bool>,
    /// The state after the last change, which the next one makes an undo step of.
    now: RefCell<State>,
    undo: RefCell<Vec<State>>,
    redo: RefCell<Vec<State>>,
    last: Cell<Option<Instant>>,
    changed: Box<dyn Fn()>,
}

/// How much larger a heading is, here and on the cards.
fn heading_scale(level: u8) -> f64 { if level == 1 { 1.45 } else { 1.2 } }

/// What GTK takes for the end of a line besides `\n`. Keep and the formatting know only that.
const OTHER_BREAKS: [char; 2] = ['\r', '\u{2029}'];

/// The same with every line break as `\n`.
fn breaks(rich: &Rich) -> Rich {
    if !rich.text.contains(OTHER_BREAKS) { return rich.clone(); }
    let (mut text, mut attrs) = (String::with_capacity(rich.text.len()), Vec::with_capacity(rich.attrs.len()));
    let mut chars = rich.text.chars().zip(&rich.attrs).peekable();
    while let Some((c, attr)) = chars.next() {
        if c == '\r' && chars.peek().is_some_and(|(c, _)| *c == '\n') { continue; }
        // The others never carry a heading.
        if OTHER_BREAKS.contains(&c) { text.push('\n'); attrs.push(0); } else { text.push(c); attrs.push(*attr); }
    }
    attrs.extend(rich.attrs.last());
    Rich::new(&text, &attrs)
}

impl Body {
    /// `changed` runs after every change made by the user.
    pub fn new(view: &sourceview5::View, changed: impl Fn() + 'static) -> Rc<Self> {
        let buffer = view.buffer();
        buffer.set_enable_undo(false);
        let table = buffer.tag_table();
        let tag = |t: gtk4::TextTag| { table.add(&t); t };
        let bar = gtk4::Box::builder().spacing(2).css_classes(["toolbar", "halla-format"]).halign(gtk4::Align::Center).build();
        let add = |b: gtk4::ToggleButton, tip: &str| {
            b.set_tooltip_text(Some(tip));
            b.set_focus_on_click(false);
            b.add_css_class("flat");
            b.update_property(&[gtk4::accessible::Property::Label(tip.split(" (").next().unwrap_or(tip))]);
            bar.append(&b);
            b
        };
        // Headings come first, so that bold in a heading is on top.
        let headings = [1, 2].map(|level| {
            (tag(gtk4::TextTag::builder().scale(heading_scale(level)).weight(700).pixels_above_lines(if level == 1 { 6 } else { 4 }).build()),
             add(gtk4::ToggleButton::builder().label(format!("H{level}")).build(), &format!("Heading {level} (Ctrl+Alt+{level})")))
        });
        bar.append(&gtk4::Separator::new(gtk4::Orientation::Vertical));
        let icon = |name: &str| gtk4::ToggleButton::builder().icon_name(name).build();
        let inline = [
            (BOLD, tag(gtk4::TextTag::builder().weight(800).build()), add(icon("format-text-bold-symbolic"), "Bold (Ctrl+B)")),
            (ITALIC, tag(gtk4::TextTag::builder().style(pango::Style::Italic).build()), add(icon("format-text-italic-symbolic"), "Italic (Ctrl+I)")),
            (UNDERLINE, tag(gtk4::TextTag::builder().underline(pango::Underline::Single).build()), add(icon("format-text-underline-symbolic"), "Underline (Ctrl+U)")),
        ];
        bar.append(&gtk4::Separator::new(gtk4::Orientation::Vertical));
        let clear = gtk4::Button::builder().icon_name("edit-clear-all-symbolic").tooltip_text("Clear formatting (Ctrl+\\)").focus_on_click(false).css_classes(["flat"]).build();
        bar.append(&clear);

        let me = Rc::new(Self {
            view: view.clone(), bar, buffer, inline, headings, typing: Cell::default(), end: Cell::default(), inserting: Cell::default(), busy: Cell::default(),
            now: RefCell::new(State { rich: Rich::new("", &[]), cursor: 0 }), undo: RefCell::default(), redo: RefCell::default(), last: Cell::default(), changed: Box::new(changed),
        });
        for (bit, _, b) in &me.inline { let bit = *bit; b.connect_clicked(glib::clone!(#[weak] me, move |_| me.toggle(bit))); }
        for (level, (_, b)) in (1..).zip(&me.headings) { b.connect_clicked(glib::clone!(#[weak] me, move |_| me.toggle_heading(level))); }
        clear.connect_clicked(glib::clone!(#[weak] me, move |_| me.clear()));

        me.buffer.connect_insert_text(glib::clone!(#[weak] me, move |b, at, text| {
            if text.contains(OTHER_BREAKS) {
                b.stop_signal_emission_by_name("insert-text");
                return b.insert(at, &breaks(&Rich::new(text, &[])).text);
            }
            if !me.busy.get() { me.inserting.set(Some((at.offset(), me.level(at.line())))); }
        }));
        me.buffer.connect_closure("insert-text", true, glib::closure_local!(#[weak] me, move |_: gtk4::TextBuffer, _: gtk4::TextIter, text: &str, _: i32| {
            if let Some((at, level)) = me.inserting.take() { me.inserted(at, text, level); }
        }));
        me.buffer.connect_closure("delete-range", true, glib::closure_local!(#[weak] me, move |b: gtk4::TextBuffer, at: gtk4::TextIter, _: gtk4::TextIter| {
            if me.busy.get() { return; }
            // Joined lines look like the first of them.
            let first = b.iter_at_line(at.line()).unwrap_or_else(|| b.start_iter());
            let level = if b.char_count() == 0 { 0 } else if first.ends_line() { me.level(at.line()) } else { me.tagged_level(&first) };
            me.set_level(at.line(), level);
            me.settle(false);
        }));
        me.buffer.connect_cursor_position_notify(glib::clone!(#[weak] me, move |_| if !me.busy.get() && me.inserting.get().is_none() { me.look_at_cursor(); }));
        me.buffer.connect_has_selection_notify(glib::clone!(#[weak] me, move |_| if !me.busy.get() { me.show_state(); }));

        let keys = gtk4::EventControllerKey::builder().propagation_phase(gtk4::PropagationPhase::Capture).build();
        keys.connect_key_pressed(glib::clone!(#[weak] me, #[upgrade_or] glib::Propagation::Proceed, move |_, key, _, mods| if me.view.is_editable() && me.key(key, mods) { glib::Propagation::Stop } else { glib::Propagation::Proceed }));
        me.view.add_controller(keys);
        me
    }

    fn key(&self, key: gdk::Key, mods: gdk::ModifierType) -> bool {
        use gdk::ModifierType as M;
        let mods = mods & (M::CONTROL_MASK | M::ALT_MASK | M::SHIFT_MASK);
        if mods == M::CONTROL_MASK {
            match key.to_lower() {
                gdk::Key::b => self.toggle(BOLD),
                gdk::Key::i => self.toggle(ITALIC),
                gdk::Key::u => self.toggle(UNDERLINE),
                gdk::Key::backslash => self.clear(),
                gdk::Key::z => self.undo_once(),
                gdk::Key::y => self.redo_once(),
                _ => return false,
            }
        } else if mods == M::CONTROL_MASK | M::SHIFT_MASK && key.to_lower() == gdk::Key::z {
            self.redo_once();
        } else if mods == M::CONTROL_MASK | M::ALT_MASK {
            match key {
                gdk::Key::_0 => self.heading(0),
                gdk::Key::_1 => self.toggle_heading(1),
                gdk::Key::_2 => self.toggle_heading(2),
                _ => return false,
            }
        } else { return false; }
        true
    }

    // ── reading ──

    pub fn rich(&self) -> Rich {
        let b = &self.buffer;
        let text = b.text(&b.start_iter(), &b.end_iter(), true);
        let mut attrs = Vec::with_capacity(b.char_count() as usize + 1);
        let mut from = b.start_iter();
        while !from.is_end() {
            let mut to = from;
            if !to.forward_to_tag_toggle(None::<&gtk4::TextTag>) { to = b.end_iter(); }
            let attr = self.inline_at(&from) | heading_attr(self.tagged_level(&from));
            attrs.resize(to.offset() as usize, attr);
            from = to;
        }
        attrs.push(heading_attr(self.end.get()));
        let mut rich = Rich::new(&text, &attrs);
        rich.attrs = rich.visible();
        Rich::new(&text, &rich.attrs)
    }

    fn inline_at(&self, at: &gtk4::TextIter) -> u8 { self.inline.iter().filter(|(_, t, _)| at.has_tag(t)).fold(0, |a, (bit, ..)| a | bit) }
    fn tagged_level(&self, at: &gtk4::TextIter) -> u8 { (1..).zip(&self.headings).find(|(_, (t, _))| at.has_tag(t)).map_or(0, |(l, _)| l) }

    fn line_end(&self, line: i32) -> gtk4::TextIter {
        let mut at = self.buffer.iter_at_line(line).unwrap_or_else(|| self.buffer.end_iter());
        if !at.ends_line() { at.forward_to_line_end(); }
        at
    }

    fn level(&self, line: i32) -> u8 {
        let end = self.line_end(line);
        if end.is_end() { self.end.get() } else { self.tagged_level(&end) }
    }

    fn cursor(&self) -> gtk4::TextIter { self.buffer.iter_at_mark(&self.buffer.get_insert()) }

    // ── changing ──

    fn set_level(&self, line: i32, level: u8) {
        let (from, mut to) = (self.buffer.iter_at_line(line).unwrap_or_else(|| self.buffer.end_iter()), self.line_end(line));
        if to.is_end() { self.end.set(level); } else { to.forward_char(); }
        for (l, (tag, _)) in (1..).zip(&self.headings) {
            if l == level { self.buffer.apply_tag(tag, &from, &to); } else { self.buffer.remove_tag(tag, &from, &to); }
        }
    }

    fn inserted(&self, at: i32, text: &str, level: u8) {
        let (from, to) = (self.buffer.iter_at_offset(at), self.buffer.iter_at_offset(at + text.chars().count() as i32));
        for (bit, tag, _) in &self.inline {
            if self.typing.get() & bit != 0 { self.buffer.apply_tag(tag, &from, &to); } else { self.buffer.remove_tag(tag, &from, &to); }
        }
        let (first, last) = (from.line(), to.line());
        if first == last { self.set_level(first, level); } else {
            // Enter at the end of a heading starts a normal line, and at its start moves it down.
            let rest = !to.ends_line();
            self.set_level(first, if rest && self.line_end(first).starts_line() { 0 } else { level });
            for line in first + 1..last { self.set_level(line, 0); }
            self.set_level(last, if rest { level } else { 0 });
        }
        self.settle(false);
    }

    /// Bold, italic or underline for the selection, or else for what is typed next.
    pub fn toggle(&self, bit: u8) {
        if let Some((from, to)) = self.buffer.selection_bounds() {
            let tag = &self.inline.iter().find(|(b, ..)| *b == bit).expect("one of three").1;
            if self.selected(&from, &to) & bit != 0 { self.buffer.remove_tag(tag, &from, &to); } else { self.buffer.apply_tag(tag, &from, &to); }
            self.settle(true);
        } else {
            self.typing.set(self.typing.get() ^ bit);
            self.show_state();
        }
    }

    pub fn toggle_heading(&self, level: u8) {
        let on = self.lines().any(|l| self.level(l) != level);
        self.heading(if on { level } else { 0 });
    }

    pub fn heading(&self, level: u8) {
        for l in self.lines() { self.set_level(l, level); }
        self.settle(true);
    }

    /// Make the selection plain, or the whole line when nothing is selected.
    pub fn clear(&self) {
        let (from, to) = self.buffer.selection_bounds().unwrap_or_else(|| {
            let line = self.cursor().line();
            (self.buffer.iter_at_line(line).unwrap_or_else(|| self.buffer.end_iter()), self.line_end(line))
        });
        for (_, tag, _) in &self.inline { self.buffer.remove_tag(tag, &from, &to); }
        self.typing.set(0);
        self.heading(0);
    }

    fn lines(&self) -> std::ops::RangeInclusive<i32> {
        match self.buffer.selection_bounds() {
            // A selection that ends at the start of a line doesn't include it.
            Some((from, to)) => from.line()..=if to.starts_line() { to.line() - 1 } else { to.line() },
            None => { let l = self.cursor().line(); l..=l }
        }
    }

    /// What the whole selection has.
    fn selected(&self, from: &gtk4::TextIter, to: &gtk4::TextIter) -> u8 {
        let (mut all, mut at, mut any) = (BOLD | ITALIC | UNDERLINE, *from, false);
        while at < *to {
            let mut next = at;
            if !next.forward_to_tag_toggle(None::<&gtk4::TextTag>) || next > *to { next = *to; }
            // Line breaks have no looks of their own.
            if self.buffer.text(&at, &next, true).chars().any(|c| c != '\n') { all &= self.inline_at(&at); any = true; }
            at = next;
        }
        if any { all } else { 0 }
    }

    // ── state ──

    /// After a change by the user: remember it for undo and tell the editor.
    fn settle(&self, alone: bool) {
        let new = State { rich: self.rich(), cursor: self.buffer.cursor_position() };
        if self.now.borrow().rich != new.rich {
            if alone || self.last.get().is_none_or(|t| t.elapsed() > GROUP) {
                let mut undo = self.undo.borrow_mut();
                undo.push(self.now.borrow().clone());
                if undo.len() > UNDO_STEPS { undo.remove(0); }
            }
            self.last.set((!alone).then(Instant::now));
            self.redo.borrow_mut().clear();
            self.now.replace(new);
            (self.changed)();
        }
        self.show_state();
    }

    pub fn undo_once(&self) { self.step(&self.undo, &self.redo); }
    pub fn redo_once(&self) { self.step(&self.redo, &self.undo); }

    fn step(&self, from: &RefCell<Vec<State>>, to: &RefCell<Vec<State>>) {
        let Some(state) = from.borrow_mut().pop() else { return };
        self.show(&state.rich, state.cursor);
        to.borrow_mut().push(self.now.replace(state));
        self.last.set(None);
        self.view.scroll_mark_onscreen(&self.buffer.get_insert());
        (self.changed)();
    }

    /// Show a note as stored, if it differs. Earlier steps belong to another text then.
    pub fn set(&self, text: &str, attrs: &[u8]) {
        let rich = breaks(&Rich::new(text, attrs));
        if self.rich() == rich { return; }
        let cursor = self.buffer.cursor_position();
        self.show(&rich, cursor);
        self.now.replace(State { rich, cursor });
        self.undo.borrow_mut().clear();
        self.redo.borrow_mut().clear();
        self.last.set(None);
    }

    fn show(&self, rich: &Rich, cursor: i32) {
        self.busy.set(true);
        let b = &self.buffer;
        let (start, end) = b.bounds();
        if b.text(&start, &end, true) != rich.text { b.set_text(&rich.text); }
        let (start, end) = b.bounds();
        for tag in self.inline.iter().map(|(_, t, _)| t).chain(self.headings.iter().map(|(t, _)| t)) { b.remove_tag(tag, &start, &end); }
        for (bit, tag, _) in &self.inline {
            let mut from = None;
            for (i, on) in rich.attrs.iter().map(|a| a & bit != 0).chain([false]).enumerate() {
                match (from, on) {
                    (None, true) => from = Some(i),
                    (Some(f), false) => { b.apply_tag(tag, &b.iter_at_offset(f as i32), &b.iter_at_offset(i as i32)); from = None; }
                    _ => {}
                }
            }
        }
        let ends = rich.text.chars().zip(&rich.attrs).filter(|(c, _)| *c == '\n').map(|(_, a)| *a).chain(rich.attrs.last().copied());
        // Without this the level of a line whose tags are all gone stays behind.
        self.end.set(0);
        for (line, attr) in (0..).zip(ends) { if heading(attr) > 0 { self.set_level(line, heading(attr)); } }
        b.place_cursor(&b.iter_at_offset(cursor.min(b.char_count())));
        self.busy.set(false);
        self.look_at_cursor();
    }

    /// What is typed next looks like the character before the cursor, or the one after it at the
    /// start of a line.
    fn look_at_cursor(&self) {
        let mut at = self.cursor();
        if !at.starts_line() { at.backward_char(); }
        self.typing.set(if at.ends_line() { 0 } else { self.inline_at(&at) });
        self.show_state();
    }

    fn show_state(&self) {
        let on = self.buffer.selection_bounds().map_or(self.typing.get(), |(from, to)| self.selected(&from, &to));
        for (bit, _, b) in &self.inline { b.set_active(on & bit != 0); }
        for (level, (_, b)) in (1..).zip(&self.headings) { b.set_active(self.lines().all(|l| self.level(l) == level)); }
    }
}

/// Formatting for a label that shows the start of a note.
pub fn attributes(text: &str, format: &[u8]) -> pango::AttrList {
    let list = pango::AttrList::new();
    if format.is_empty() { return list; }
    let add = |mut a: pango::Attribute, from: usize, to: usize| { a.set_start_index(from as u32); a.set_end_index(to as u32); list.insert(a); };
    let mut line = 0;
    let size = text.len();
    for ((at, c), attr) in text.char_indices().chain([(size, '\n')]).zip(format) {
        if c == '\n' {
            if heading(*attr) > 0 {
                add(pango::AttrFloat::new_scale(heading_scale(heading(*attr))).into(), line, at);
                add(pango::AttrInt::new_weight(pango::Weight::Bold).into(), line, at);
            }
            line = at + 1;
            continue;
        }
        let to = at + c.len_utf8();
        if attr & BOLD != 0 { add(pango::AttrInt::new_weight(pango::Weight::Bold).into(), at, to); }
        if attr & ITALIC != 0 { add(pango::AttrInt::new_style(pango::Style::Italic).into(), at, to); }
        if attr & UNDERLINE != 0 { add(pango::AttrInt::new_underline(pango::Underline::Single).into(), at, to); }
    }
    list
}
