//! Branching dialogue format. Game-specific values belong to the imported profile.
use super::*;
use crate::extensions::JsonCodec;
use serde_json::value::RawValue;

pub(crate) const DIALOGUE: JsonCodec = JsonCodec {
    validate: validate_dialogue,
    search: dialogue_text,
    duplicate: duplicate_dialogue,
};

// A library copy must be exportable alongside the original. Preserve the
// graph, profile and draft state verbatim, changing only the export filename.
fn duplicate_dialogue(source: &str, sources: &[&str]) -> Result<String, StoreError> {
    #[derive(Deserialize)]
    struct Export {
        filename: String,
    }
    let invalid = |_| StoreError::InvalidExtension("Invalid dialogue filename.");
    let mut body: BTreeMap<String, Box<RawValue>> =
        serde_json::from_str(source).map_err(invalid)?;
    let name = serde_json::from_str::<Export>(source)
        .map_err(invalid)?
        .filename;
    let used = sources
        .iter()
        .filter_map(|source| serde_json::from_str::<Export>(source).ok())
        .map(|export| filename_key(&export.filename))
        .collect::<HashSet<_>>();
    let stem = &name[..name.len() - 5];
    for number in 2.. {
        let suffix = format!("-{number}.json");
        let mut end = stem.len().min(200 - suffix.len());
        while !stem.is_char_boundary(end) {
            end -= 1;
        }
        let candidate = format!("{}{}", &stem[..end], suffix);
        if !used.contains(&filename_key(&candidate)) {
            body.insert(
                "filename".into(),
                serde_json::value::to_raw_value(&candidate).map_err(invalid)?,
            );
            return serde_json::to_string(&body).map_err(invalid);
        }
    }
    unreachable!("finite dialogue library")
}

fn valid_group(value: &Value, depth: u8) -> bool {
    depth <= 2
        && value
            .get("all")
            .or_else(|| value.get("any"))
            .and_then(Value::as_array)
            .is_some_and(|terms| {
                terms.iter().all(|term| {
                    term.is_object()
                        && ((term.get("all").is_none() && term.get("any").is_none())
                            || valid_group(term, depth + 1))
                })
            })
}

fn records(value: &Value, key: &str, test: impl Fn(&Value) -> bool) -> bool {
    value.get(key).is_none_or(|list| {
        list.as_array()
            .is_some_and(|entries| entries.iter().all(|v| v.is_object() && test(v)))
    })
}

fn valid_path(path: &Value, allow_end: bool) -> bool {
    path.get("next")
        .is_some_and(|v| v.is_string() || (allow_end && v.is_null()))
        && path.get("when").is_none_or(|group| valid_group(group, 1))
        && records(path, "effects", |_| true)
}

// Only enforce an editable structure. Unresolved destinations, blank lines
// and incomplete game rules are useful work and can be saved as drafts.
fn validate_dialogue(body: &Value) -> Result<(), StoreError> {
    let fail = || {
        StoreError::InvalidExtension(
            "Invalid or unsupported dialogue. Check its filename, profile, nodes and replies.",
        )
    };
    let profile = &body["profile"];
    let data = &body["data"];
    let v2 = data["version"] == 2;
    if body["version"] != 1
        || !body["filename"]
            .as_str()
            .is_some_and(|name| valid_filename(name, ".json"))
        || !body["draft"].is_boolean()
        || !(profile == "generic"
            || (profile["version"] == 1
                && profile["id"]
                    .as_str()
                    .is_some_and(|id| !id.trim().is_empty() && id != "generic")
                && profile["name"]
                    .as_str()
                    .is_some_and(|name| !name.trim().is_empty())
                && profile["catalog"].is_object()))
        || (!v2 && data["version"] != 1)
        || !data["entity"].is_string()
        || !data["start"].is_string()
        || !records(data, "openings", |path| valid_path(path, false))
        || (!v2 && data.get("openings").is_some())
    {
        return Err(fail());
    }
    let nodes = data["nodes"]
        .as_array()
        .filter(|n| !n.is_empty())
        .ok_or_else(fail)?;
    let mut ids = HashSet::new();
    for node in nodes {
        let id = node["id"].as_str().ok_or_else(fail)?;
        if !ids.insert(id)
            || id.split(['-', '_']).any(|s| {
                s.is_empty()
                    || !s
                        .bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            })
            || !node["text"].is_string()
            || node.get("speaker").is_some_and(|v| !v.is_string())
            || node.get("note").is_some_and(|v| !v.is_string())
            || node.get("story_opening").is_some_and(|v| !v.is_boolean())
            || (!v2 && node.get("variants").is_some())
            || !records(node, "variants", |v| {
                v["text"].is_string() && v.get("when").is_none_or(|group| valid_group(group, 1))
            })
            || !node["choices"].is_array()
            || !records(node, "choices", |reply| {
                reply["text"].is_string()
                    && valid_path(reply, true)
                    && records(reply, "routes", |path| valid_path(path, true))
                    && (v2
                        || ["routes", "when", "effects"]
                            .iter()
                            .all(|key| reply.get(*key).is_none()))
            })
        {
            return Err(fail());
        }
    }
    Ok(())
}

fn dialogue_text(body: &Value) -> String {
    fn collect<'a>(value: &'a Value, text: &mut Vec<&'a str>) {
        match value {
            Value::String(s) if !s.is_empty() => text.push(s),
            Value::Array(values) => {
                for v in values {
                    collect(v, text);
                }
            }
            Value::Object(object) => {
                for (key, v) in object {
                    if key != "position" {
                        collect(v, text);
                    }
                }
            }
            _ => {}
        }
    }
    // Search the writing and references, excluding unrelated catalogue data.
    let mut text = Vec::new();
    collect(&body["data"], &mut text);
    collect(&body["filename"], &mut text);
    text.join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
