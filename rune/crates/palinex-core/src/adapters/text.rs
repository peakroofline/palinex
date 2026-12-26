//! Turns the content of a log record into the text that Palinex stores.

use std::borrow::Cow;

use serde_json::Value;

use super::{truncate_event_content, MAX_EVENT_CONTENT_BYTES};

/// Longest preview, in characters.
const MESSAGE_PREVIEW: usize = 16_000;
const OTHER_PREVIEW: usize = 4_000;
/// Shorter data URIs, such as small icons in a page, stay in the text.
const MIN_BINARY_CHARS: usize = 256;

/// The part of an event that search and reports read. It borrows the text when
/// nothing is cut.
pub fn preview<'a>(event_type: &str, text: &'a str) -> Cow<'a, str> {
    let limit = if event_type == "message" {
        MESSAGE_PREVIEW
    } else {
        OTHER_PREVIEW
    };
    let cut = match text.char_indices().nth(limit) {
        Some((end, _)) => &text[..end],
        None => text,
    };
    if cut.len() > MAX_EVENT_CONTENT_BYTES {
        Cow::Owned(truncate_event_content(cut))
    } else {
        Cow::Borrowed(cut)
    }
}

/// The type and size of binary data that is not stored.
fn binary_note(kind: &str, mime: &str, base64: &str) -> String {
    let bytes = base64.trim_end_matches('=').len() * 3 / 4;
    let label = [kind, mime]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    format!("[{label}, {bytes} bytes]")
}

/// Replace base64 data URIs with their type and size.
pub fn without_binary(text: &str) -> Cow<'_, str> {
    const MARK: &str = ";base64,";
    if !text.contains(MARK) {
        return Cow::Borrowed(text);
    }
    let mut out = String::new();
    let mut rest = text;
    while let Some(mark) = rest.find(MARK) {
        let data = &rest[mark + MARK.len()..];
        let length = data
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || b"+/=-_".contains(b))
            .count();
        let start = rest[..mark].rfind("data:").filter(|start| {
            rest[start + 5..mark]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/+.-;=".contains(&b))
        });
        match start {
            Some(start) if length >= MIN_BINARY_CHARS => {
                out.push_str(&rest[..start]);
                out.push_str(&binary_note("", &rest[start + 5..mark], &data[..length]));
            }
            _ => out.push_str(&rest[..mark + MARK.len() + length]),
        }
        rest = &data[length..];
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// The text of a message or tool result, which is a string, one block or a
/// list of blocks.
pub fn content_text(content: &Value) -> String {
    match content {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .map(content_text)
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Object(_) => block_text(content),
        other => other.to_string(),
    }
}

/// The text of a message, followed by notes on its images and files. The text
/// comes first because titles are made from it.
pub fn message_text(content: &Value) -> String {
    let Value::Array(blocks) = content else {
        return content_text(content);
    };
    let (text, other): (Vec<&Value>, Vec<&Value>) = blocks
        .iter()
        .partition(|b| b.is_string() || b["text"].is_string());
    let parts = text.into_iter().chain(other).map(content_text);
    parts
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn block_text(block: &Value) -> String {
    if let Some(text) = block["text"].as_str() {
        return text.to_string();
    }
    let kind = block["type"].as_str().unwrap_or("");
    // Claude puts binary data in `source`, Gemini in `inlineData`, and tools
    // that speak MCP put it in the block.
    for holder in [&block["source"], &block["inlineData"], block] {
        let mime = ["media_type", "mimeType", "mime_type", "mime"]
            .iter()
            .find_map(|key| holder[*key].as_str());
        let data = holder["data"].as_str().or(holder["blob"].as_str());
        if let (Some(mime), Some(data)) = (mime, data) {
            return binary_note(kind, mime, data);
        }
    }
    if let Some(url) = block["image_url"].as_str() {
        return without_binary(url).into_owned();
    }
    if let Some(name) = block["tool_name"]
        .as_str()
        .filter(|_| kind == "tool_reference")
    {
        return format!("[tool {name}]");
    }
    for key in ["content", "resource"] {
        if !block[key].is_null() {
            return content_text(&block[key]);
        }
    }
    block.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_preview_is_cut_and_short_text_is_not_copied() {
        assert!(matches!(preview("message", "short"), Cow::Borrowed(_)));
        let long = "é".repeat(20_000);
        assert_eq!(preview("message", &long).chars().count(), 16_000);
        assert_eq!(preview("tool_result", &long).chars().count(), 4_000);
        assert!(preview("message", &"漢".repeat(16_000)).ends_with("[truncated]"));
    }

    #[test]
    fn binary_data_becomes_its_type_and_size() {
        let data = "A".repeat(400);
        let uri = format!("before data:image/png;base64,{data} after");
        assert_eq!(
            without_binary(&uri),
            "before [image/png, 300 bytes] after".to_string()
        );
        let small = "url(data:image/gif;base64,R0lGOD==) and ;base64, alone";
        assert_eq!(without_binary(small), small);

        let blocks = json!([
            {"type": "text", "text": "one"},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": data}},
            {"type": "image", "mimeType": "image/jpeg", "data": data},
            {"type": "input_image", "image_url": format!("data:image/webp;base64,{data}")},
            {"type": "tool_reference", "tool_name": "Read"},
            "two"
        ]);
        assert_eq!(
            content_text(&blocks),
            "one\n[image image/png, 300 bytes]\n[image image/jpeg, 300 bytes]\n\
             [image/webp, 300 bytes]\n[tool Read]\ntwo"
        );
        assert_eq!(content_text(&Value::Null), "");
    }
}
