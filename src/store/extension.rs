//! Storage shared by typed JSON documents. Keep the exact source for history,
//! portable transfers and disk conflicts. Never put JSON in the HTML field.
use super::*;
use serde_json::Value;
mod dialogue;
pub(crate) use dialogue::DIALOGUE;

pub(crate) const MAX_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ExtensionBody {
    pub kind: String,
    pub source: String,
    text: Arc<str>,
}

impl ExtensionBody {
    pub fn from_source(kind: &str, source: String) -> Result<Self, StoreError> {
        let codec = extensions::by_type(kind)
            .and_then(|m| m.codec.as_ref())
            .ok_or(StoreError::UnknownExtension)?;
        if source.len() > MAX_BYTES {
            return Err(StoreError::InvalidExtension("This document exceeds 8 MiB."));
        }
        let value: Value = serde_json::from_str(&source)
            .map_err(|_| StoreError::InvalidExtension("Invalid extension JSON."))?;
        (codec.validate)(&value)?;
        Ok(Self {
            kind: kind.to_owned(),
            source,
            text: (codec.search)(&value).into(),
        })
    }

    pub(super) fn duplicate(
        &self,
        documents: &HashMap<Uuid, Document>,
        space: Option<Uuid>,
    ) -> Result<Self, StoreError> {
        let codec = extensions::by_type(&self.kind)
            .and_then(|m| m.codec.as_ref())
            .ok_or(StoreError::UnknownExtension)?;
        let sources = documents
            .values()
            .filter(|doc| doc.space_id == space)
            .filter_map(|doc| doc.extension.as_ref())
            .filter(|body| body.kind == self.kind)
            .map(|body| body.source.as_str())
            .collect::<Vec<_>>();
        Self::from_source(&self.kind, (codec.duplicate)(&self.source, &sources)?)
    }

    pub fn suffix(&self) -> &'static str {
        extensions::suffix(&self.kind).expect("validated extension type")
    }

    pub fn search_text(&self) -> String {
        self.text.to_string()
    }
}

impl Document {
    pub(super) fn search_text(&self) -> String {
        self.extension
            .as_ref()
            .map_or_else(|| html_to_text(&self.content), ExtensionBody::search_text)
    }

    pub(super) fn body_suffix(&self) -> &'static str {
        if let Some(ext) = &self.extension {
            return ext.suffix();
        }
        self.drawing
            .as_ref()
            .map_or(MARKDOWN_SUFFIX, DrawingBody::suffix)
    }
}

fn settings_key(kind: &str, space: Option<Uuid>) -> String {
    let scope = space.map_or_else(|| "general".to_owned(), |id| id.to_string());
    format!("{kind}/{scope}")
}

impl Store {
    pub(crate) async fn extension_settings(
        &self,
        kind: &str,
        space: Option<Uuid>,
    ) -> Result<Option<Value>, StoreError> {
        let state = self.state.read().await;
        state.require_space(space)?;
        Ok(state
            .index
            .extension_settings
            .get(&settings_key(kind, space))
            .cloned())
    }

    pub(crate) async fn save_extension_settings(
        &self,
        kind: &str,
        space: Option<Uuid>,
        settings: Value,
    ) -> Result<(), StoreError> {
        let mut state = self.state.write().await;
        state.require_space(space)?;
        let key = settings_key(kind, space);
        if state.index.extension_settings.get(&key) != Some(&settings) {
            let mut index = state.index.clone();
            index.extension_settings.insert(key, settings);
            state.commit_index(index, &[]).await?;
        }
        Ok(())
    }

    pub(crate) async fn extension_documents(
        &self,
        kind: &str,
        space: Option<Uuid>,
    ) -> Result<Vec<Document>, StoreError> {
        let ids = {
            let state = self.state.read().await;
            state.require_space(space)?;
            state
                .index
                .documents
                .iter()
                .filter(|(_, meta)| {
                    meta.deleted_at.is_none()
                        && meta.space_id == space
                        && meta.extension.as_deref() == Some(kind)
                })
                .map(|(&id, _)| id)
                .collect::<Vec<_>>()
        };
        let mut documents = Vec::with_capacity(ids.len());
        for id in ids {
            let doc = self.open(id).await?.ok_or(StoreError::FileChanged)?;
            if doc.space_id != space {
                return Err(StoreError::FileChanged);
            }
            documents.push(doc);
        }
        Ok(documents)
    }

    pub(crate) async fn save_extension(
        &self,
        id: Uuid,
        kind: &str,
        title: &str,
        source: String,
        space: Option<Option<Uuid>>,
        revision: Option<&str>,
    ) -> Result<Document, StoreError> {
        let body = ExtensionBody::from_source(kind, source)?;
        let title = normalize_title(title);
        let mut state = self.state.write().await;
        state.require_document_space(id)?;
        state.refresh_markdown(id).await?;
        let mut document = match state.documents.get(&id) {
            Some(previous) => {
                if previous.extension.as_ref().map(|b| b.kind.as_str()) != Some(kind) {
                    return Err(StoreError::WrongDocumentFormat);
                }
                if previous.deleted_at.is_some() || previous.file_revision().as_deref() != revision
                {
                    return Err(StoreError::FileChanged);
                }
                if previous.extension.as_ref() == Some(&body) && previous.title == title {
                    return Ok(previous.clone());
                }
                let mut next = previous.clone();
                next.updated_at = now_millis().max(next.updated_at.saturating_add(1));
                next
            }
            None => {
                if revision.is_some() || state.index.documents.contains_key(&id) {
                    return Err(StoreError::FileChanged);
                }
                let mut draft = Document::blank(id);
                draft.space_id = space.flatten();
                state.require_space(draft.space_id)?;
                draft
            }
        };
        document.title = title;
        document.extension = Some(body);
        state.persist(document).await
    }
}
