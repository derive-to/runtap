use std::collections::HashMap;

use rmcp::model::{CallToolResult, ContentBlock, ResourceContents};
use serde_json::{Map, Value, json};

const MAX_DEPTH: usize = 64;

#[derive(Hash, PartialEq, Eq)]
enum MediaKey {
    Image {
        mime_type: String,
        data: String,
    },
    Audio {
        mime_type: String,
        data: String,
    },
    Blob {
        uri: String,
        mime_type: Option<String>,
        blob: String,
    },
}

struct Lifter {
    blocks: Vec<ContentBlock>,
    seen: HashMap<MediaKey, usize>,
}

impl Lifter {
    fn new() -> Self {
        Self {
            blocks: Vec::new(),
            seen: HashMap::new(),
        }
    }

    fn insert(&mut self, key: MediaKey, build: impl FnOnce() -> ContentBlock) -> usize {
        if let Some(&index) = self.seen.get(&key) {
            return index;
        }
        self.blocks.push(build());
        let index = self.blocks.len();
        self.seen.insert(key, index);
        index
    }

    fn walk(&mut self, value: Value, depth: usize) -> Value {
        if depth >= MAX_DEPTH {
            return value;
        }
        match value {
            Value::Array(items) => Value::Array(
                items
                    .into_iter()
                    .map(|item| self.walk(item, depth + 1))
                    .collect(),
            ),
            Value::Object(map) => {
                if let Some(placeholder) = self.try_lift(&map) {
                    return placeholder;
                }
                Value::Object(
                    map.into_iter()
                        .map(|(k, v)| (k, self.walk(v, depth + 1)))
                        .collect(),
                )
            }
            primitive => primitive,
        }
    }

    fn try_lift(&mut self, map: &Map<String, Value>) -> Option<Value> {
        let kind = map.get("type")?.as_str()?;
        match kind {
            "image" | "audio" => {
                if !map.keys().all(|k| {
                    matches!(
                        k.as_str(),
                        "type" | "mimeType" | "data" | "annotations" | "_meta"
                    )
                }) {
                    return None;
                }
                let mime_type = map.get("mimeType")?.as_str().filter(|s| !s.is_empty())?;
                let data = map.get("data")?.as_str().filter(|s| !s.is_empty())?;
                let key = if kind == "image" {
                    MediaKey::Image {
                        mime_type: mime_type.to_owned(),
                        data: data.to_owned(),
                    }
                } else {
                    MediaKey::Audio {
                        mime_type: mime_type.to_owned(),
                        data: data.to_owned(),
                    }
                };
                let index = self.insert(key, || {
                    if kind == "image" {
                        ContentBlock::image(data, mime_type)
                    } else {
                        ContentBlock::audio(data, mime_type)
                    }
                });
                Some(json!({
                    "type": kind,
                    "mimeType": mime_type,
                    "contentIndex": index,
                }))
            }
            "resource" => {
                if !map
                    .keys()
                    .all(|k| matches!(k.as_str(), "type" | "resource" | "annotations" | "_meta"))
                {
                    return None;
                }
                let resource = map.get("resource")?.as_object()?;
                if !resource
                    .keys()
                    .all(|k| matches!(k.as_str(), "uri" | "mimeType" | "blob" | "_meta"))
                {
                    return None;
                }
                let uri = resource.get("uri")?.as_str().filter(|s| !s.is_empty())?;
                let blob = resource.get("blob")?.as_str().filter(|s| !s.is_empty())?;
                let mime_type = match resource.get("mimeType") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) if !s.is_empty() => Some(s.as_str()),
                    _ => return None,
                };
                let key = MediaKey::Blob {
                    uri: uri.to_owned(),
                    mime_type: mime_type.map(str::to_owned),
                    blob: blob.to_owned(),
                };
                let index = self.insert(key, || {
                    let mut contents = ResourceContents::blob(blob, uri);
                    if let Some(mt) = mime_type {
                        contents = contents.with_mime_type(mt);
                    }
                    ContentBlock::resource(contents)
                });
                let mut placeholder = Map::new();
                placeholder.insert("type".into(), Value::String("resource".into()));
                placeholder.insert("uri".into(), Value::String(uri.to_owned()));
                if let Some(mt) = mime_type {
                    placeholder.insert("mimeType".into(), Value::String(mt.to_owned()));
                }
                placeholder.insert("contentIndex".into(), Value::from(index));
                Some(Value::Object(placeholder))
            }
            _ => None,
        }
    }
}

pub(super) fn lift_media(value: Value) -> (Value, Vec<ContentBlock>) {
    let mut lifter = Lifter::new();
    let cleaned = lifter.walk(value, 0);
    (cleaned, lifter.blocks)
}

pub(super) fn tool_result(value: Value) -> CallToolResult {
    tool_result_with_schema(value, false)
}

pub(crate) fn tool_result_with_schema(value: Value, preserve_structured: bool) -> CallToolResult {
    let original = if preserve_structured && value.is_object() {
        Some(value.clone())
    } else {
        None
    };
    let (cleaned, media) = lift_media(value);
    if media.is_empty() {
        return if cleaned.is_object() {
            CallToolResult::structured(cleaned)
        } else {
            CallToolResult::success(vec![ContentBlock::text(cleaned.to_string())])
        };
    }
    let mut blocks = Vec::with_capacity(1 + media.len());
    blocks.push(ContentBlock::text(cleaned.to_string()));
    blocks.extend(media);
    let mut result = CallToolResult::success(blocks);
    result.structured_content = if let Some(orig) = original {
        Some(orig)
    } else if cleaned.is_object() {
        Some(cleaned)
    } else {
        None
    };
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_json_is_unchanged() {
        let input = json!({
            "items": [{"id": 1, "name": "hello"}, {"type": "image", "id": 2, "mimeType": "image/png", "data": "abc"}],
            "count": 2,
            "nested": {"ok": true}
        });
        let (cleaned, blocks) = lift_media(input.clone());
        assert_eq!(cleaned, input);
        assert!(blocks.is_empty());
    }

    #[test]
    fn lifts_and_deduplicates_images_audio_and_blob_resources() {
        let input = json!({
            "chart": { "type": "image", "mimeType": "image/png", "data": "iVBORw0KGgo=" },
            "duplicate_chart": { "type": "image", "mimeType": "image/png", "data": "iVBORw0KGgo=" },
            "clip": { "type": "audio", "mimeType": "audio/wav", "data": "UklGRg==" },
            "attachments": [
                {
                    "type": "resource",
                    "resource": {
                        "uri": "file:///report.pdf",
                        "mimeType": "application/pdf",
                        "blob": "JVBERi0xLjQ="
                    }
                },
                {
                    "type": "resource",
                    "resource": {
                        "uri": "file:///report.pdf",
                        "mimeType": "application/pdf",
                        "blob": "JVBERi0xLjQ="
                    }
                }
            ]
        });

        let (cleaned, blocks) = lift_media(input);
        assert_eq!(blocks.len(), 3);
        // serde_json::Map is a BTreeMap, so keys are visited alphabetically:
        // attachments (1) -> chart / duplicate_chart (2) -> clip (3).
        assert_eq!(
            cleaned,
            json!({
                "attachments": [
                    { "type": "resource", "uri": "file:///report.pdf", "mimeType": "application/pdf", "contentIndex": 1 },
                    { "type": "resource", "uri": "file:///report.pdf", "mimeType": "application/pdf", "contentIndex": 1 }
                ],
                "chart": { "type": "image", "mimeType": "image/png", "contentIndex": 2 },
                "clip": { "type": "audio", "mimeType": "audio/wav", "contentIndex": 3 },
                "duplicate_chart": { "type": "image", "mimeType": "image/png", "contentIndex": 2 }
            })
        );

        match &blocks[0].as_resource().unwrap().resource {
            ResourceContents::BlobResourceContents {
                uri,
                mime_type,
                blob,
                ..
            } => {
                assert_eq!(uri, "file:///report.pdf");
                assert_eq!(mime_type.as_deref(), Some("application/pdf"));
                assert_eq!(blob, "JVBERi0xLjQ=");
            }
            other => panic!("expected blob resource, got {other:?}"),
        }
        assert_eq!(blocks[1].as_image().unwrap().mime_type, "image/png");
        assert_eq!(blocks[1].as_image().unwrap().data, "iVBORw0KGgo=");
        assert_eq!(blocks[2].as_audio().unwrap().mime_type, "audio/wav");
        assert_eq!(blocks[2].as_audio().unwrap().data, "UklGRg==");
    }

    #[test]
    fn tool_result_attaches_lifted_blocks_after_json_text() {
        let input = json!({
            "preview": { "type": "image", "mimeType": "image/webp", "data": "UklGRh4=" }
        });
        let result = tool_result(input);
        assert_eq!(result.content.len(), 2);
        let text = result.content[0].as_text().unwrap().text.as_str();
        assert!(!text.contains("UklGRh4="));
        assert!(text.contains("\"contentIndex\":1"));
        assert_eq!(result.content[1].as_image().unwrap().data, "UklGRh4=");
        assert_eq!(
            result.structured_content.unwrap()["preview"]["contentIndex"],
            json!(1)
        );
    }

    #[test]
    fn tool_result_with_schema_preserves_original_structured_content_alongside_lifted_media() {
        let input = json!({
            "preview": { "type": "image", "mimeType": "image/webp", "data": "UklGRh4=" }
        });
        let result = tool_result_with_schema(input.clone(), true);
        assert_eq!(result.content.len(), 2);
        assert!(
            !result.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("UklGRh4=")
        );
        assert_eq!(result.content[1].as_image().unwrap().data, "UklGRh4=");
        assert_eq!(result.structured_content, Some(input));
    }

    #[test]
    fn tool_result_preserves_structured_content_for_plain_objects() {
        let input = json!({ "ok": true, "count": 3 });
        let result = tool_result(input.clone());
        assert_eq!(result.structured_content, Some(input));
    }
}
