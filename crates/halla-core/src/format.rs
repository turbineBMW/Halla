//! Headings, bold, italic and underline.
//!
//! Keep stores a formatted note as a Google Docs document: a list of commands that insert text and
//! style ranges, each change with a revision number. Halla's texts travel the older way, as plain
//! text nodes, which the server merges into the document by itself. Only formatting uses the
//! commands here.
use serde_json::{Value, json};

pub const BOLD: u8 = 1;
pub const ITALIC: u8 = 2;
pub const UNDERLINE: u8 = 4;
const INLINE: u8 = 7;
const HEADING: u8 = 0x30;
const STYLES: [(u8, &str, &str); 3] = [(BOLD, "ts_bd", "ts_bd_i"), (ITALIC, "ts_it", "ts_it_i"), (UNDERLINE, "ts_un", "ts_un_i")];

/// The heading level (0, 1 or 2) in a line end's attributes.
pub fn heading(attr: u8) -> u8 { (attr & HEADING) >> 4 }
pub fn heading_attr(level: u8) -> u8 { (level << 4) & HEADING }

/// Text with attributes for each character, plus one more for the end. Bold, italic and underline
/// sit on the characters; the level of a heading is on the line break after it (or on the end).
#[derive(Clone, Debug, PartialEq)]
pub struct Rich { pub text: String, pub attrs: Vec<u8> }

impl Rich {
    /// `attrs` may be empty for plain text; anything else of the wrong length is made to fit.
    pub fn new(text: &str, attrs: &[u8]) -> Self {
        let mut attrs = attrs.to_vec();
        attrs.resize(text.chars().count() + 1, 0);
        Self { text: text.into(), attrs }
    }

    /// The attributes that can be seen, or nothing for plain text.
    pub fn visible(&self) -> Vec<u8> {
        let mut out: Vec<u8> = self.attrs.clone();
        for (a, c) in out.iter_mut().zip(self.text.chars()) { *a &= if c == '\n' { HEADING } else { INLINE }; }
        if let Some(end) = out.last_mut() { *end &= HEADING; }
        if out.iter().all(|a| *a == 0) { out.clear(); }
        out
    }

    /// The same formatting after the text changed to `text`, following the server's rules: new
    /// characters look like the one before them, new line breaks end a normal paragraph.
    pub fn rebase(&self, text: &str) -> Rich {
        if self.text == text { return self.clone(); }
        let (old, new): (Vec<char>, Vec<char>) = (self.text.chars().collect(), text.chars().collect());
        let head = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
        let tail = old[head..].iter().rev().zip(new[head..].iter().rev()).take_while(|(a, b)| a == b).count();
        let mut attrs = self.attrs[..head].to_vec();
        let like = attrs.last().map_or(0, |a| a & INLINE);
        attrs.resize(new.len() - tail, like);
        attrs.extend(&self.attrs[old.len() - tail..]);
        Rich { text: text.into(), attrs }
    }

    /// Our wanted formatting after the server's went from `before` to `after`: what we changed
    /// stays, everything else follows the server.
    pub fn merge(&self, before: &Rich, after: &Rich) -> Rich {
        let (before, after) = (before.rebase(&self.text), after.rebase(&self.text));
        let pick = |mask: u8, w: u8, b: u8, a: u8| if w & mask == b & mask { a & mask } else { w & mask };
        let attrs = self.attrs.iter().zip(before.attrs).zip(after.attrs)
            .map(|((w, b), a)| [BOLD, ITALIC, UNDERLINE, HEADING].iter().fold(0, |all, m| all | pick(*m, *w, b, a))).collect();
        Rich { text: self.text.clone(), attrs }
    }
}

/// A note's document as the server has it.
#[derive(Clone, Debug, PartialEq)]
pub struct Doc { pub section: String, pub rich: Rich }

impl Doc {
    pub fn new(section: &str) -> Self { Self { section: section.into(), rich: Rich::new("", &[]) } }

    /// Read a snapshot. `None` for documents Halla can't format: lists, and notes mixing the two.
    pub fn from_snapshot(chunks: &Value) -> Option<Self> {
        let mut doc = Self::new("");
        for chunk in chunks.as_array()? {
            let commands: Value = serde_json::from_str(chunk.as_str()?).ok()?;
            for c in commands.as_array()? { doc.apply(c)?; }
        }
        (!doc.section.is_empty()).then_some(doc)
    }

    /// Run one command. `None` if it isn't understood, after which the document can't be trusted.
    pub fn apply(&mut self, command: &Value) -> Option<()> {
        let c = command.as_array()?;
        match c.first()?.as_str()? {
            "docs-mlti" => c.get(1)?.as_array()?.iter().try_for_each(|c| self.apply(c)),
            "sct-add" => {
                if !self.section.is_empty() || c.get(3)?.as_str()? != "txt" { return None; }
                self.section = c.get(2)?.as_str()?.into();
                Some(())
            }
            "docs-nestedModel" => {
                if c.get(1)?.get(2)?.as_str()? != self.section { return None; }
                self.edit(c.get(2)?)
            }
            _ => None,
        }
    }

    fn edit(&mut self, c: &Value) -> Option<()> {
        match c["ty"].as_str()? {
            "mlti" => c["mts"].as_array()?.iter().try_for_each(|c| self.edit(c)),
            "null" => Some(()),
            "is" => {
                let (at, new) = (self.index(&c["ibi"])?, c["s"].as_str()?);
                let like = at.checked_sub(1).map_or(0, |i| self.rich.attrs[i] & INLINE);
                self.rich.attrs.splice(at..at, new.chars().map(|_| like));
                let byte = self.byte(at);
                self.rich.text.insert_str(byte, new);
                Some(())
            }
            "ds" => {
                let (from, to) = self.range(c)?;
                if to >= self.rich.attrs.len() { return None; }
                let bytes = self.byte(from)..self.byte(to);
                self.rich.text.replace_range(bytes, "");
                self.rich.attrs.drain(from..to);
                Some(())
            }
            "as" => {
                let ((from, to), sm) = (self.range(c)?, &c["sm"]);
                match c["st"].as_str()? {
                    "text" => for (bit, on, inherit) in STYLES {
                        // The second one set means the first is to be ignored.
                        let on = match (sm[on].as_bool(), sm[inherit].as_bool()) {
                            (_, Some(true)) => false,
                            (Some(on), _) => on,
                            (None, None) => continue,
                            (None, Some(false)) => return None,
                        };
                        for a in &mut self.rich.attrs[from..to] { *a = if on { *a | bit } else { *a & !bit }; }
                    },
                    "paragraph" => if let Some(level) = sm.get("ps_hd") {
                        // Levels Keep doesn't offer itself look like the smaller heading.
                        let level = heading_attr(level.as_u64().map_or(0, |l| l.min(2) as u8));
                        let ends: Vec<usize> = self.rich.text.chars().enumerate().filter(|(i, c)| *c == '\n' && (from..to).contains(i)).map(|(i, _)| i)
                            .chain((to == self.rich.attrs.len()).then(|| to - 1)).collect();
                        for i in ends { self.rich.attrs[i] = self.rich.attrs[i] & INLINE | level; }
                    },
                    _ => {}
                }
                Some(())
            }
            _ => None,
        }
    }

    /// The character at a position; the server counts UTF-16 units from 1.
    fn index(&self, position: &Value) -> Option<usize> {
        let position = position.as_u64()?;
        let mut at = 1;
        for (i, c) in self.rich.text.chars().enumerate() {
            if at >= position { return (at == position).then_some(i); }
            at += c.len_utf16() as u64;
        }
        (at == position).then(|| self.rich.attrs.len() - 1)
    }

    /// Both ends of a range are included on the server; here the second one isn't.
    fn range(&self, c: &Value) -> Option<(usize, usize)> {
        let from = self.index(&c["si"])?;
        let end = c["ei"].as_u64()? + 1;
        let to = self.index(&json!(end)).or_else(|| {
            // One past the end of the document.
            (end == self.rich.text.encode_utf16().count() as u64 + 2).then_some(self.rich.attrs.len())
        })?;
        (from < to).then_some((from, to))
    }

    fn byte(&self, index: usize) -> usize { self.rich.text.char_indices().nth(index).map_or(self.rich.text.len(), |(b, _)| b) }

    fn nested(&self, command: Value) -> Value { json!(["docs-nestedModel", ["text", 1, self.section], command]) }

    /// The commands that turn the document's formatting into `want`, which is for the same text.
    pub fn commands(&self, want: &Rich) -> Vec<Value> {
        debug_assert_eq!(self.rich.text, want.text);
        let mut out = Vec::new();
        // The open run: first and last position, new attributes, and which of them changed.
        let mut run: Option<(usize, usize, u8, u8)> = None;
        let flush = |run: &mut Option<(usize, usize, u8, u8)>, out: &mut Vec<Value>| if let Some((si, ei, new, changed)) = run.take() {
            let mut sm = json!({});
            for (bit, on, inherit) in STYLES { if changed & bit != 0 { sm[on] = json!(new & bit != 0); sm[inherit] = json!(new & bit == 0); } }
            out.push(self.nested(json!({"ty": "as", "st": "text", "si": si, "ei": ei, "sm": sm})));
        };
        let mut at = 1;
        for ((c, old), new) in want.text.chars().map(Some).chain([None]).zip(&self.rich.attrs).zip(&want.attrs) {
            let (first, last) = (at, at + c.map_or(1, char::len_utf16) - 1);
            at = last + 1;
            if matches!(c, None | Some('\n')) {
                flush(&mut run, &mut out);
                if (old ^ new) & HEADING != 0 { out.push(self.nested(json!({"ty": "as", "st": "paragraph", "si": first, "ei": last, "sm": {"ps_hd": heading(*new)}}))); }
                continue;
            }
            let (new, changed) = (new & INLINE, (old ^ new) & INLINE);
            match &mut run {
                Some((_, ei, n, ch)) if *n == new && *ch == changed => *ei = last,
                _ => { flush(&mut run, &mut out); if changed != 0 { run = Some((first, last, new, changed)); } }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn styled(parts: &[(&str, u8)]) -> Rich {
        let text: String = parts.iter().map(|(t, _)| *t).collect();
        let mut attrs: Vec<u8> = parts.iter().flat_map(|(t, a)| t.chars().map(|_| *a)).collect();
        attrs.push(0);
        Rich { text, attrs }
    }
    fn as_command(st: &str, si: usize, ei: usize, sm: Value) -> Value { json!(["docs-nestedModel", ["text", 1, "s"], {"ty": "as", "st": st, "si": si, "ei": ei, "sm": sm}]) }

    /// As recorded from the real server.
    #[test]
    fn reads_a_snapshot_and_the_changes_after_it() {
        let snapshot = json!([
            ["sct-add", 0, "s", "txt"],
            ["docs-nestedModel", ["text", 1, "s"], {"ty": "is", "ibi": 1, "s": "Test\nBigger\n🦐 plain bold end"}],
            as_command("paragraph", 12, 12, json!({"ps_hdid": "h.x", "ps_hd": 1})),
            as_command("text", 22, 25, json!({"ts_bd": true, "ts_bd_i": false})),
            as_command("text", 26, 26, json!({"ts_bd": true, "ts_bd_i": true})),
        ]);
        let mut d = Doc::from_snapshot(&json!([snapshot.to_string()])).unwrap();
        let h1 = heading_attr(1);
        assert_eq!(d.rich, styled(&[("Test\nBigger", 0), ("\n", h1), ("🦐 plain ", 0), ("bold", BOLD), (" end", 0)]));
        // A line break inside the heading, a letter before the bold word and one in it.
        let is = |ibi: usize, s: &str| json!(["docs-nestedModel", ["text", 1, "s"], {"ty": "is", "ibi": ibi, "s": s}]);
        d.apply(&json!(["docs-mlti", [is(9, "\n"), is(23, "X"), is(26, "Y"), ["docs-nestedModel", ["text", 1, "s"], {"ty": "ds", "si": 29, "ei": 32}]]])).unwrap();
        assert_eq!(d.rich, styled(&[("Test\nBig\nger", 0), ("\n", h1), ("🦐 plain X", 0), ("boYld", BOLD)]));
        // The last line's level is on the end.
        let end = d.rich.text.encode_utf16().count() + 1;
        d.apply(&as_command("paragraph", end, end, json!({"ps_hd": 2}))).unwrap();
        assert_eq!(heading(*d.rich.attrs.last().unwrap()), 2);
        assert!(d.apply(&json!(["something-new", 1])).is_none());
        assert!(d.apply(&as_command("text", end, end + 1, json!({"ts_bd": true}))).is_none(), "out of range");
    }

    #[test]
    fn commands_lead_to_what_is_wanted() {
        // Every pair of a few formattings of the same text, with wide characters in it.
        let text = "🦐a\nbc\n\nd🦐";
        let n = text.chars().count() + 1;
        let some: Vec<Rich> = (0..40u32).map(|seed| Rich::new(text, &(0..n as u32).map(|i| { let x = (seed * 7919 + i / (1 + seed % 3) * 104_729) % 251; (x as u8 & INLINE) | heading_attr((x % 3) as u8) }).collect::<Vec<_>>())).collect();
        for from in &some {
            for to in &some {
                let mut d = Doc { section: "s".into(), rich: from.clone() };
                for c in d.commands(to) { d.apply(&c).unwrap(); }
                assert_eq!(d.rich.visible(), to.visible());
                assert!(d.commands(to).is_empty());
            }
        }
    }

    #[test]
    fn formatting_follows_the_text() {
        let r = styled(&[("Big", 0), ("\n", heading_attr(1)), ("a ", 0), ("bold", BOLD), (" z", 0)]);
        assert_eq!(r.rebase("Big\na boXld z"), styled(&[("Big", 0), ("\n", heading_attr(1)), ("a ", 0), ("boXld", BOLD), (" z", 0)]));
        assert_eq!(r.rebase("").visible(), Vec::<u8>::new());
        assert_eq!(r.rebase(&r.text), r);
    }

    #[test]
    fn both_sides_formatting_is_combined() {
        let base = styled(&[("one two three", 0)]);
        let ours = styled(&[("one", BOLD), (" two three", 0)]);
        let theirs = styled(&[("one", ITALIC), (" two ", 0), ("three", UNDERLINE)]);
        assert_eq!(ours.merge(&base, &theirs), styled(&[("one", BOLD | ITALIC), (" two ", 0), ("three", UNDERLINE)]));
    }
}
