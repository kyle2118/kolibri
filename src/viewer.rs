//! Response body viewer: folding pretty-printed JSON, find-in-body, and
//! overlaying match/placeholder styles on a highlighted LayoutJob.

use eframe::egui::text::{ByteIndex, LayoutJob, LayoutSection, TextFormat};
use std::collections::HashSet;
use std::ops::Range;

/// A foldable `{ … }` or `[ … ]` block, by line number.
#[derive(Debug, PartialEq)]
pub struct Fold {
    /// Line ending with `{` or `[`.
    pub open: usize,
    /// Line starting with the matching `}` or `]`.
    pub close: usize,
    /// Direct children (keys or array items).
    pub items: usize,
}

/// Foldable blocks of pretty-printed JSON (one value per line), ordered by
/// opening line. Empty `{}` / `[]` stay on one line and are not foldable.
pub fn folds(text: &str) -> Vec<Fold> {
    let mut out: Vec<Fold> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    for (i, line) in text.split('\n').enumerate() {
        let t = line.trim();
        if t.starts_with('}') || t.starts_with(']') {
            if let Some(k) = stack.pop() {
                out[k].close = i;
            }
            continue;
        }
        if let Some(&k) = stack.last() {
            out[k].items += 1;
        }
        if t.ends_with('{') || t.ends_with('[') {
            stack.push(out.len());
            out.push(Fold { open: i, close: usize::MAX, items: 0 });
        }
    }
    // Blocks cut off by a truncated body can't be folded.
    out.retain(|f| f.close != usize::MAX);
    out
}

/// The text actually shown: the body with collapsed blocks replaced by
/// `{ … 3 keys }` style placeholders.
#[derive(Debug, Default)]
pub struct Visible {
    pub text: String,
    /// Copied pieces: (visible start, body start, length), in order.
    segs: Vec<(usize, usize, usize)>,
    /// Inserted placeholder text (" … 3 items ").
    pub placeholders: Vec<Range<usize>>,
    /// For each visible line, the fold (index into `folds`) that opens on it.
    pub line_fold: Vec<Option<usize>>,
}

impl Visible {
    fn copy(&mut self, body: &str, r: Range<usize>) {
        let vis = self.text.len();
        self.text.push_str(&body[r.clone()]);
        match self.segs.last_mut() {
            Some((vs, bs, len)) if *vs + *len == vis && *bs + *len == r.start => *len += r.len(),
            _ => self.segs.push((vis, r.start, r.len())),
        }
    }

    /// Where a byte range of the body is shown, if it is not folded away.
    pub fn map(&self, r: &Range<usize>) -> Option<Range<usize>> {
        let i = self.segs.partition_point(|s| s.1 <= r.start).checked_sub(1)?;
        let (vs, bs, len) = self.segs[i];
        (r.end <= bs + len).then(|| vs + r.start - bs..vs + r.end - bs)
    }
}

pub fn visible(body: &str, folds: &[Fold], collapsed: &HashSet<usize>) -> Visible {
    let mut starts = vec![0];
    starts.extend(body.match_indices('\n').map(|(i, _)| i + 1));
    let line = |i: usize| starts[i]..starts.get(i + 1).copied().unwrap_or(body.len());
    let mut fold_at = vec![None; starts.len()];
    for (k, f) in folds.iter().enumerate() {
        fold_at[f.open] = Some(k);
    }

    let mut v = Visible { text: String::with_capacity(body.len()), ..Default::default() };
    let mut i = 0;
    while i < starts.len() {
        let r = line(i);
        match fold_at[i] {
            Some(k) if collapsed.contains(&folds[k].open) => {
                let f = &folds[k];
                let open_end = if body[r.clone()].ends_with('\n') { r.end - 1 } else { r.end };
                v.copy(body, r.start..open_end);
                let noun = match (body[r.start..open_end].ends_with('['), f.items == 1) {
                    (true, true) => "item",
                    (true, false) => "items",
                    (false, true) => "key",
                    (false, false) => "keys",
                };
                let at = v.text.len();
                v.text.push_str(&format!(" … {} {noun} ", f.items));
                v.placeholders.push(at..v.text.len());
                let c = line(f.close);
                let indent = body[c.clone()].len() - body[c.clone()].trim_start().len();
                v.copy(body, c.start + indent..c.end);
                v.line_fold.push(Some(k));
                i = f.close + 1;
            }
            k => {
                v.copy(body, r);
                v.line_fold.push(k);
                i += 1;
            }
        }
    }
    v
}

/// Expand every collapsed block that hides line `line`. True if any changed.
pub fn reveal_line(line: usize, folds: &[Fold], collapsed: &mut HashSet<usize>) -> bool {
    let mut changed = false;
    for f in folds.iter().filter(|f| f.open < line && line <= f.close) {
        changed |= collapsed.remove(&f.open);
    }
    changed
}

/// Line number of byte offset `at`.
pub fn line_of(text: &str, at: usize) -> usize {
    text.as_bytes()[..at].iter().filter(|&&b| b == b'\n').count()
}

/// Non-overlapping matches of `query` (ASCII case-insensitive), at most `limit`.
pub fn find(text: &str, query: &str, limit: usize) -> Vec<Range<usize>> {
    let (hay, q) = (text.as_bytes(), query.as_bytes());
    let mut out = Vec::new();
    if q.is_empty() {
        return out;
    }
    let mut i = 0;
    while i + q.len() <= hay.len() && out.len() < limit {
        if hay[i..i + q.len()].eq_ignore_ascii_case(q) {
            out.push(i..i + q.len());
            i += q.len();
        } else {
            i += 1;
        }
    }
    out
}

/// Restyle byte ranges of `job` (sorted, non-overlapping), splitting its
/// sections where needed.
pub fn overlay<M: Copy>(job: &mut LayoutJob, marks: &[(Range<usize>, M)], style: impl Fn(&mut TextFormat, M)) {
    if marks.is_empty() {
        return;
    }
    let mut out = Vec::with_capacity(job.sections.len() + marks.len() * 2);
    let piece = |sec: &LayoutSection, r: Range<usize>, m: Option<M>| {
        let mut format = sec.format.clone();
        if let Some(m) = m {
            style(&mut format, m);
        }
        LayoutSection { leading_space: 0.0, byte_range: ByteIndex(r.start)..ByteIndex(r.end), format }
    };
    let mut k = 0;
    for sec in &job.sections {
        let (s, e) = (sec.byte_range.start.0, sec.byte_range.end.0);
        let mut pos = s;
        while k < marks.len() && marks[k].0.end <= pos {
            k += 1;
        }
        while pos < e {
            match marks.get(k) {
                Some((r, m)) if r.start < e => {
                    let (ms, me) = (r.start.max(pos), r.end.min(e));
                    if ms > pos {
                        out.push(piece(sec, pos..ms, None));
                    }
                    out.push(piece(sec, ms..me, Some(*m)));
                    pos = me;
                    if r.end <= e {
                        k += 1;
                    }
                }
                _ => {
                    out.push(piece(sec, pos..e, None));
                    pos = e;
                }
            }
        }
    }
    if let Some(first) = out.first_mut() {
        first.leading_space = job.sections.first().map_or(0.0, |s| s.leading_space);
    }
    job.sections = out;
}

/// Suggested file name for saving a response: the URL's last path segment,
/// with an extension from the Content-Type when it has none.
pub fn file_name(url: &str, content_type: Option<&str>) -> String {
    let path = url.split(['?', '#']).next().unwrap_or("");
    let path = path.split_once("://").map_or(path, |(_, rest)| rest);
    let last = path.split_once('/').map_or("", |(_, p)| p).rsplit('/').next().unwrap_or("");
    let clean: String = last
        .chars()
        .map(|c| if c.is_alphanumeric() || "-_.".contains(c) { c } else { '_' })
        .collect();
    let base = if clean.trim_matches(['.', '_']).is_empty() { "response".to_owned() } else { clean };
    if base.contains('.') {
        return base;
    }
    let ct = content_type.unwrap_or("").to_ascii_lowercase();
    let ext = [
        ("json", "json"),
        ("html", "html"),
        ("xml", "xml"),
        ("csv", "csv"),
        ("javascript", "js"),
        ("css", "css"),
        ("svg", "svg"),
        ("png", "png"),
        ("jpeg", "jpg"),
        ("gif", "gif"),
        ("webp", "webp"),
        ("pdf", "pdf"),
        ("zip", "zip"),
        ("text/", "txt"),
    ]
    .iter()
    .find(|(k, _)| ct.contains(k))
    .map(|(_, e)| *e);
    match ext {
        Some(e) => format!("{base}.{e}"),
        None => base,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &str = "{\n    \"a\": [\n        1,\n        2\n    ],\n    \"b\": {\n        \"c\": {}\n    },\n    \"d\": \"x\"\n}";

    #[test]
    fn finds_folds_with_child_counts() {
        assert_eq!(
            folds(BODY),
            [
                Fold { open: 0, close: 9, items: 3 },
                Fold { open: 1, close: 4, items: 2 },
                Fold { open: 5, close: 7, items: 1 },
            ]
        );
    }

    #[test]
    fn collapsed_blocks_become_placeholders() {
        let f = folds(BODY);
        let v = visible(BODY, &f, &HashSet::from([1, 5]));
        assert_eq!(v.text, "{\n    \"a\": [ … 2 items ],\n    \"b\": { … 1 key },\n    \"d\": \"x\"\n}");
        assert_eq!(v.line_fold, [Some(0), Some(1), Some(2), None, None]);
        assert_eq!(&v.text[v.placeholders[0].clone()], " … 2 items ");
        // "x" maps to its new place; "2" is folded away.
        let x = BODY.find("\"x\"").unwrap();
        let shown = v.map(&(x..x + 3)).unwrap();
        assert_eq!(&v.text[shown], "\"x\"");
        let two = BODY.find('2').unwrap();
        assert_eq!(v.map(&(two..two + 1)), None);
        // Nothing collapsed: shown as is.
        assert_eq!(visible(BODY, &f, &HashSet::new()).text, BODY);
    }

    #[test]
    fn revealing_a_line_expands_its_blocks() {
        let f = folds(BODY);
        let mut c = HashSet::from([0, 1, 5]);
        assert!(reveal_line(2, &f, &mut c));
        assert_eq!(c, HashSet::from([5]));
        assert!(!reveal_line(8, &f, &mut c));
    }

    #[test]
    fn find_is_case_insensitive() {
        assert_eq!(find("Abc aBC abc", "abc", 10), [0..3, 4..7, 8..11]);
        assert_eq!(find("aaaa", "aa", 10), [0..2, 2..4]);
        assert_eq!(find("abc", "", 10), []);
        assert_eq!(find("ab ab ab", "ab", 2).len(), 2);
    }

    #[test]
    fn overlay_splits_sections() {
        let mut job = LayoutJob::simple_singleline("hello world".into(), Default::default(), Default::default());
        overlay(&mut job, &[(2..4, true), (6..11, false)], |f, m| f.italics = m);
        let parts: Vec<_> = job
            .sections
            .iter()
            .map(|s| (s.byte_range.start.0..s.byte_range.end.0, s.format.italics))
            .collect();
        assert_eq!(parts, [(0..2, false), (2..4, true), (4..6, false), (6..11, false)]);
    }

    #[test]
    fn suggests_file_names() {
        assert_eq!(file_name("https://a.test/users/21?x=1", Some("application/json")), "21.json");
        assert_eq!(file_name("https://a.test/logo.png", Some("image/png")), "logo.png");
        assert_eq!(file_name("https://a.test/", Some("text/html; charset=utf-8")), "response.html");
        assert_eq!(file_name("a.test", None), "response");
    }
}
