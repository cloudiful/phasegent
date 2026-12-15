use super::{PhasegentError, Value, description};
use serde_json::json;

pub(super) fn encode(text: &str) -> Value {
    let blocks: Vec<_> = text
        .split('\n')
        .map(|line| {
            let content = if line.is_empty() {
                vec![]
            } else {
                vec![json!({"type":"text","text":line})]
            };
            json!({"type":"paragraph","content":content})
        })
        .collect();
    json!({"version":1,"type":"doc","content":blocks})
}

pub(super) fn plain(doc: &Value) -> Result<String, PhasegentError> {
    let text = description(doc)?;
    if doc.is_null() {
        return Ok(text);
    }
    let rich =
        || PhasegentError::config("Jira rich text cannot be safely interpreted as plain text");
    if doc.as_object().is_none_or(|o| o.len() != 3) {
        return Err(rich());
    }
    for block in doc["content"].as_array().ok_or_else(rich)? {
        if block["type"] != "paragraph"
            || block
                .as_object()
                .is_none_or(|o| o.keys().any(|k| k != "type" && k != "content"))
        {
            return Err(rich());
        }
        if let Some(nodes) = block.get("content") {
            for node in nodes.as_array().ok_or_else(rich)? {
                let size = node.as_object().ok_or_else(rich)?.len();
                match node["type"].as_str() {
                    Some("text") if size == 2 && node["text"].is_string() => (),
                    Some("hardBreak") if size == 1 => (),
                    _ => return Err(rich()),
                }
            }
        }
    }
    Ok(text)
}
