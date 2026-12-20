use super::*;

fn card_line(line: &str) -> bool {
    line.trim()
        .strip_prefix(['-', '*', '+'])
        .is_some_and(|tail| tail.starts_with([' ', '\t']))
}

// Like cardMarkdown in board-markdown.js, unwrap a plain or Markdown
// fence only if it encloses the entire description.
fn wraps_card(label: &str, marker: usize, rest: &str) -> bool {
    if !label.is_empty()
        && !label.eq_ignore_ascii_case("md")
        && !label.eq_ignore_ascii_case("markdown")
    {
        return false;
    }
    let mut lines = rest.split(['\n', '\r']);
    lines.any(|line| closes_fence(line, marker))
        && lines
            .find(|line| !line.trim().is_empty())
            .is_none_or(|line| column_heading(line) || card_line(line))
}

fn code_ranges(text: &str, board: bool) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    let mut fence = None;
    let mut wrapper = None;
    let mut column = false;
    let mut card_start = false;
    let mut offset = 0;
    for line in text.split_inclusive(['\n', '\r']) {
        let start = offset;
        offset += line.len();
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if wrapper.is_some_and(|size| closes_fence(line, size)) {
            wrapper = None;
            fence = None;
            continue;
        }
        if let Some(marker) = fence {
            if closes_fence(line, marker) {
                fence = None;
            } else if line.contains("/doc/") {
                ranges.push(start..offset);
            }
            continue;
        }
        if let Some(marker) = opening_fence(line) {
            if card_start && wraps_card(trimmed[marker..].trim(), marker, &text[offset..]) {
                wrapper = Some(marker);
            } else {
                fence = Some(marker);
            }
            card_start = false;
            if line.contains("/doc/") {
                ranges.push(start..offset);
            }
            continue;
        }
        if board && wrapper.is_none() {
            column |= column_heading(line);
            card_start = column && card_line(line);
        }
        if !line.contains("/doc/") {
            continue;
        }
        let mut rest = line;
        while let Some(at) = rest.find(['\\', '`']) {
            rest = &rest[at..];
            if let Some(tail) = rest.strip_prefix('\\') {
                rest = tail.strip_prefix(['\\', '`']).unwrap_or(tail);
                continue;
            }
            let (len, code) = markdown::code_span(rest);
            if code.is_some_and(|s| s.contains("/doc/")) {
                let open = offset - rest.len();
                ranges.push(open..open + len);
            }
            rest = &rest[len..];
        }
    }
    ranges
}

// Change URL destinations only. Never search/replace a UUID in prose, a URL
// on another host, a drawing label or the bytes of a picture.
fn rewrite(
    text: &str,
    kind: &Kind,
    origin: &str,
    ids: &BTreeMap<Uuid, Uuid>,
    links: &mut BTreeSet<(Uuid, String)>,
) -> String {
    let mut code = if *kind != Kind::Drawing && text.contains('`') && text.contains("/doc/") {
        code_ranges(text, *kind == Kind::Board)
    } else {
        Vec::new()
    }
    .into_iter()
    .peekable();
    let mut result = String::new();
    let mut start = 0;
    for (pos, _) in text.match_indices("/doc/") {
        while code.next_if(|range| range.end <= pos).is_some() {}
        if code.peek().is_some_and(|range| range.contains(&pos)) {
            continue;
        }
        let before = &text[..pos];
        let prefix = before
            .get(before.len().saturating_sub(origin.len())..)
            .filter(|s| s.eq_ignore_ascii_case(origin))
            .unwrap_or("");
        let left = &before[..before.len() - prefix.len()];
        let destination = if *kind == Kind::Drawing {
            left.ends_with("\"link\":\"")
        } else {
            left.ends_with("](")
                || left.ends_with("](<")
                || left.ends_with("href=\"")
                || left.ends_with("href='")
                || left.ends_with('<')
        };
        if !destination || left.len() < start {
            continue;
        }
        let end = pos + 5 + 36;
        let Some(id) = text.get(pos + 5..end).and_then(|s| Uuid::parse_str(s).ok()) else {
            continue;
        };
        if text[end..].starts_with(|c: char| !matches!(c, '?' | '#' | '"' | '\'' | ')' | '>' | ' '))
        {
            continue;
        }
        let suffix = text[end..]
            .split(['"', '\'', ')', '>', ' ', '\n'])
            .next()
            .unwrap_or("");
        let anchor = suffix
            .split_once('#')
            .map(|(_, a)| a.chars().take(1050).collect())
            .unwrap_or_default();
        links.insert((id, anchor));
        result.push_str(&text[start..left.len()]);
        result.push_str("/doc/");
        result.push_str(&ids.get(&id).unwrap_or(&id).to_string());
        start = end;
    }
    result.push_str(&text[start..]);
    result
}

impl Snapshot {
    pub(super) fn translate(
        &mut self,
        origin: &str,
        ids: &BTreeMap<Uuid, Uuid>,
    ) -> BTreeSet<(Uuid, String)> {
        let mut refs = BTreeSet::new();
        // An extension owns its JSON. Even Markdown-looking text can be
        // dialogue or script data that must survive a Space fork verbatim.
        if matches!(self.kind, Kind::Extension(_)) {
            return refs;
        }
        let mut start = 0;
        let mut source = String::new();
        for (at, _) in &mut self.embedded {
            source.push_str(&rewrite(
                &self.source[start..*at],
                &self.kind,
                origin,
                ids,
                &mut refs,
            ));
            start = *at;
            *at = source.len();
        }
        source.push_str(&rewrite(
            &self.source[start..],
            &self.kind,
            origin,
            ids,
            &mut refs,
        ));
        self.source = source;
        for old in self.attachments.keys().cloned().collect::<Vec<_>>() {
            if let Some(new_id) = markdown::attachment_owner(&old).and_then(|id| ids.get(&id)) {
                let name = format!("{new_id}{}", &old[36..]);
                self.source = self.source.replace(&old, &name);
                let asset = self.attachments.remove(&old).unwrap();
                let attrs = self.images.remove(&old).unwrap();
                self.attachments.insert(name.clone(), asset);
                self.images.insert(name, attrs);
            }
        }
        refs
    }
}

// Let the browser use the editor's exact Unicode slug and duplicate rules.
// Only send heading text for documents addressed by a fragment.
#[derive(Clone, Default, Serialize)]
pub(super) struct Headings {
    titles: BTreeMap<Uuid, Vec<String>>,
    pub(super) targets: BTreeSet<(String, Uuid, String)>,
}

impl Headings {
    pub(super) fn add(&mut self, id: Uuid, html: &str) {
        let mut titles = Vec::new();
        for tag in html.split("<h").skip(1) {
            if tag.starts_with(['1', '2', '3']) {
                if let Some((_, body)) = tag.split_once('>') {
                    if let Some((heading, _)) = body.split_once("</h") {
                        titles.push(html_to_text(heading));
                    }
                }
            }
        }
        self.titles.insert(id, titles);
    }

    pub(super) fn retain_targets(&mut self) {
        let ids: HashSet<_> = self.targets.iter().map(|(_, id, _)| *id).collect();
        self.titles.retain(|id, _| ids.contains(id));
    }
}
