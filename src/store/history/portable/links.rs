use super::*;

// Change URL destinations only. Never search/replace a UUID in prose, a URL
// on another host, a drawing label or the bytes of a picture.
fn rewrite(
    text: &str,
    drawing: bool,
    origin: &str,
    ids: &BTreeMap<Uuid, Uuid>,
    links: &mut BTreeSet<(Uuid, String)>,
) -> String {
    let mut result = String::new();
    let mut start = 0;
    for (pos, _) in text.match_indices("/doc/") {
        let before = &text[..pos];
        let prefix = before
            .get(before.len().saturating_sub(origin.len())..)
            .filter(|s| s.eq_ignore_ascii_case(origin))
            .unwrap_or("");
        let left = &before[..before.len() - prefix.len()];
        let destination = if drawing {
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
        let drawing = self.kind == Kind::Drawing;
        let mut start = 0;
        let mut source = String::new();
        for (at, _) in &mut self.embedded {
            source.push_str(&rewrite(
                &self.source[start..*at],
                drawing,
                origin,
                ids,
                &mut refs,
            ));
            start = *at;
            *at = source.len();
        }
        source.push_str(&rewrite(
            &self.source[start..],
            drawing,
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
