//! Trusted, built-in extensions. A library may enable a tool, but its files
//! never supply executable code, editor routes or filesystem suffixes.
use serde::Serialize;

use crate::{assets, store::StoreError};

#[derive(Serialize)]
pub(crate) struct Manifest {
    pub id: &'static str,
    pub name: &'static str,
    pub document_type: &'static str,
    pub label: &'static str,
    pub new_url: &'static str,
    pub suffix: &'static str,
    pub api_version: u32,
    pub description: &'static str,
    #[serde(skip)]
    pub editor: &'static str,
    // Existing Board Markdown and Draw scenes retain their native codecs.
    #[serde(skip)]
    pub codec: Option<JsonCodec>,
}

pub(crate) struct JsonCodec {
    pub validate: fn(&serde_json::Value) -> Result<(), StoreError>,
    pub search: fn(&serde_json::Value) -> String,
    pub duplicate: fn(&str, &[&str]) -> Result<String, StoreError>,
}

pub(crate) static MANIFESTS: &[Manifest] = &[
    Manifest {
        id: "boards",
        name: "Boards",
        document_type: "board",
        label: "Board",
        new_url: "/board/new",
        suffix: ".md",
        api_version: 1,
        description: "Organize Markdown into columns and cards.",
        editor: assets::BOARD_HTML,
        codec: None,
    },
    Manifest {
        id: "draw",
        name: "Draw",
        document_type: "drawing",
        label: "Drawing",
        new_url: "/draw/new",
        suffix: ".drawing.json",
        api_version: 1,
        description: "Sketch freehand with a pencil.",
        editor: assets::DRAWING_HTML,
        codec: None,
    },
    Manifest {
        id: "dialogue",
        name: "Dialogue",
        document_type: "dialogue",
        label: "Dialogue",
        new_url: "/dialogue/new",
        suffix: ".dialogue.json",
        api_version: 1,
        description: "Write branching conversations, test choices and export game dialogue.",
        editor: include_str!("../assets/dialogue/index.html"),
        codec: Some(crate::store::extension::DIALOGUE),
    },
];

pub(crate) fn by_type(kind: &str) -> Option<&'static Manifest> {
    MANIFESTS.iter().find(|m| m.document_type == kind)
}

pub(crate) fn known(id: &str) -> bool {
    MANIFESTS.iter().any(|m| m.id == id)
}

pub(crate) fn suffix(kind: &str) -> Option<&'static str> {
    by_type(kind)
        .filter(|m| m.codec.is_some())
        .map(|m| m.suffix)
}

pub(crate) fn json_suffix(filename: &str) -> Option<&'static str> {
    MANIFESTS
        .iter()
        .filter(|m| m.codec.is_some())
        .map(|m| m.suffix)
        .find(|suffix| {
            filename
                .get(filename.len().saturating_sub(suffix.len())..)
                .is_some_and(|ending| ending.eq_ignore_ascii_case(suffix))
        })
}
