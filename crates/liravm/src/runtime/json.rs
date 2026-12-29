//! Portable `#![no_std]` JSON parsing and serialization with resource bounds.

use crate::collections::{HashMap, HashSet};
use crate::heap::{Gc, GcCell};
use crate::value::Value;
use alloc::borrow::ToOwned;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use serde_json::{Map, Value as JsonValue};

const MAX_JSON_BYTES: usize = 16 * 1024 * 1024;
const MAX_JSON_NODES: usize = 1_000_000;
const MAX_JSON_DEPTH: usize = 128;
const MAX_JSON_OUTPUT_BYTES: usize = 32 * 1024 * 1024;
const JSON_SIZE_LIMIT_ERROR: &str = "input exceeds JSON size limit";
const JSON_RESOURCE_LIMIT_ERROR: &str = "input exceeds JSON resource limit";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JsonResourceError {
    Size,
    Resource,
}

#[derive(Clone, Copy)]
enum JsonFrame {
    ArrayValue,
    ArrayAfterValue,
    ObjectKey,
    ObjectColon,
    ObjectValue,
    ObjectAfterValue,
}

fn skip_json_string(bytes: &[u8], mut index: usize) -> usize {
    index += 1;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index = index.saturating_add(2),
            b'"' => return index + 1,
            _ => index += 1,
        }
    }
    bytes.len()
}

fn skip_json_primitive(bytes: &[u8], mut index: usize) -> usize {
    while index < bytes.len()
        && !bytes[index].is_ascii_whitespace()
        && !matches!(bytes[index], b',' | b']' | b'}')
    {
        index += 1;
    }
    index
}

/// Preflight JSON without using serde_json's recursive parser. This keeps
/// deeply nested adversarial input from reaching the parser before our depth
/// limit is known, while serde_json remains responsible for syntax validation.
fn check_json_resources(input: &str) -> Result<(), JsonResourceError> {
    if input.len() > MAX_JSON_BYTES {
        return Err(JsonResourceError::Size);
    }
    let bytes = input.as_bytes();
    let mut frames = Vec::new();
    let mut root_done = false;
    let mut nodes = 0usize;
    let mut index = 0usize;

    while index < bytes.len() {
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index == bytes.len() {
            break;
        }

        let byte = bytes[index];
        match frames.last_mut().copied() {
            Some(JsonFrame::ArrayAfterValue) if byte == b',' => {
                if let Some(frame) = frames.last_mut() {
                    *frame = JsonFrame::ArrayValue;
                }
                index += 1;
            }
            Some(JsonFrame::ArrayAfterValue) if byte == b']' => {
                frames.pop();
                index += 1;
            }
            Some(JsonFrame::ArrayValue) if byte == b']' => {
                frames.pop();
                index += 1;
            }
            Some(JsonFrame::ArrayValue) => {
                let depth = frames.len();
                if depth > MAX_JSON_DEPTH || nodes >= MAX_JSON_NODES {
                    return Err(JsonResourceError::Resource);
                }
                nodes += 1;
                if let Some(frame) = frames.last_mut() {
                    *frame = JsonFrame::ArrayAfterValue;
                }
                if matches!(byte, b'[' | b'{') {
                    frames.push(if byte == b'[' {
                        JsonFrame::ArrayValue
                    } else {
                        JsonFrame::ObjectKey
                    });
                    index += 1;
                } else if byte == b'"' {
                    index = skip_json_string(bytes, index);
                } else {
                    index = skip_json_primitive(bytes, index);
                }
            }
            Some(JsonFrame::ObjectKey) if byte == b'}' => {
                frames.pop();
                index += 1;
            }
            Some(JsonFrame::ObjectKey) if byte == b'"' => {
                index = skip_json_string(bytes, index);
                if let Some(frame) = frames.last_mut() {
                    *frame = JsonFrame::ObjectColon;
                }
            }
            Some(JsonFrame::ObjectColon) if byte == b':' => {
                if let Some(frame) = frames.last_mut() {
                    *frame = JsonFrame::ObjectValue;
                }
                index += 1;
            }
            Some(JsonFrame::ObjectValue) => {
                let depth = frames.len();
                if depth > MAX_JSON_DEPTH || nodes >= MAX_JSON_NODES {
                    return Err(JsonResourceError::Resource);
                }
                nodes += 1;
                if let Some(frame) = frames.last_mut() {
                    *frame = JsonFrame::ObjectAfterValue;
                }
                if matches!(byte, b'[' | b'{') {
                    frames.push(if byte == b'[' {
                        JsonFrame::ArrayValue
                    } else {
                        JsonFrame::ObjectKey
                    });
                    index += 1;
                } else if byte == b'"' {
                    index = skip_json_string(bytes, index);
                } else {
                    index = skip_json_primitive(bytes, index);
                }
            }
            Some(JsonFrame::ObjectAfterValue) if byte == b',' => {
                if let Some(frame) = frames.last_mut() {
                    *frame = JsonFrame::ObjectKey;
                }
                index += 1;
            }
            Some(JsonFrame::ObjectAfterValue) if byte == b'}' => {
                frames.pop();
                index += 1;
            }
            Some(_) => {
                // Let serde_json report malformed punctuation. Advancing here
                // still ensures malformed input cannot make this preflight loop.
                index += 1;
            }
            None if root_done => break,
            None => {
                if nodes >= MAX_JSON_NODES {
                    return Err(JsonResourceError::Resource);
                }
                nodes += 1;
                root_done = true;
                if matches!(byte, b'[' | b'{') {
                    frames.push(if byte == b'[' {
                        JsonFrame::ArrayValue
                    } else {
                        JsonFrame::ObjectKey
                    });
                    index += 1;
                } else if byte == b'"' {
                    index = skip_json_string(bytes, index);
                } else {
                    index = skip_json_primitive(bytes, index);
                }
            }
        }
    }
    Ok(())
}

struct JsonBuildState {
    nodes: usize,
}

impl JsonBuildState {
    fn visit(&mut self, depth: usize) -> Result<(), String> {
        if depth > MAX_JSON_DEPTH || self.nodes >= MAX_JSON_NODES {
            return Err(JSON_RESOURCE_LIMIT_ERROR.to_owned());
        }
        self.nodes += 1;
        Ok(())
    }
}

#[derive(Debug)]
enum JsonConvertError {
    ResourceLimit,
}

struct JsonConvertState {
    nodes: usize,
    active: HashSet<usize>,
}

impl JsonConvertState {
    fn visit(&mut self, depth: usize) -> Result<(), JsonConvertError> {
        if depth > MAX_JSON_DEPTH || self.nodes >= MAX_JSON_NODES {
            return Err(JsonConvertError::ResourceLimit);
        }
        self.nodes += 1;
        Ok(())
    }
}

pub(crate) fn parse(json_str: &str) -> Result<Value, String> {
    check_json_resources(json_str).map_err(|error| match error {
        JsonResourceError::Size => JSON_SIZE_LIMIT_ERROR.to_owned(),
        JsonResourceError::Resource => JSON_RESOURCE_LIMIT_ERROR.to_owned(),
    })?;
    let parsed: JsonValue =
        serde_json::from_str(json_str).map_err(|e| format!("JSON parse error: {}", e))?;
    let mut state = JsonBuildState { nodes: 0 };
    json_to_value(parsed, 0, &mut state)
}

fn json_to_value(
    json: JsonValue,
    depth: usize,
    state: &mut JsonBuildState,
) -> Result<Value, String> {
    state.visit(depth)?;
    match json {
        JsonValue::Null => Ok(Value::Null),
        JsonValue::Bool(b) => Ok(Value::Bool(b)),
        JsonValue::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(Value::Int(i))
            } else {
                n.as_f64()
                    .filter(|value| value.is_finite())
                    .map(Value::Float)
                    .ok_or_else(|| JSON_RESOURCE_LIMIT_ERROR.to_owned())
            }
        }
        JsonValue::String(s) => Ok(Value::String(Rc::new(s))),
        JsonValue::Array(arr) => {
            let values = arr
                .into_iter()
                .map(|value| json_to_value(value, depth + 1, state))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Value::Array(Gc::new(GcCell::new(values))))
        }
        JsonValue::Object(map) => {
            let mut obj = HashMap::new();
            for (k, v) in map {
                obj.insert(k, json_to_value(v, depth + 1, state)?);
            }
            Ok(Value::Object(Gc::new(GcCell::new(obj))))
        }
    }
}

pub(crate) fn stringify(value: &Value, pretty: bool) -> String {
    let mut state = JsonConvertState {
        nodes: 0,
        active: HashSet::new(),
    };
    let Ok(json) = value_to_json(value, 0, &mut state) else {
        return "null".to_owned();
    };
    let output = if pretty {
        serde_json::to_string_pretty(&json)
    } else {
        serde_json::to_string(&json)
    };
    match output {
        Ok(output) if output.len() <= MAX_JSON_OUTPUT_BYTES => output,
        _ => "null".to_owned(),
    }
}

fn value_to_json(
    value: &Value,
    depth: usize,
    state: &mut JsonConvertState,
) -> Result<JsonValue, JsonConvertError> {
    state.visit(depth)?;
    match value {
        Value::Null => Ok(JsonValue::Null),
        Value::Bool(b) => Ok(JsonValue::Bool(*b)),
        Value::Int(i) => Ok(JsonValue::Number((*i).into())),
        Value::Float(f) => Ok(serde_json::Number::from_f64(*f)
            .map(JsonValue::Number)
            .unwrap_or(JsonValue::Null)),
        Value::String(s) => Ok(JsonValue::String((**s).clone())),
        Value::Array(arr) => {
            let identity = Gc::as_ptr(arr) as usize;
            if !state.active.insert(identity) {
                return Ok(JsonValue::Null);
            }
            let result = arr
                .borrow()
                .iter()
                .map(|value| value_to_json(value, depth + 1, state))
                .collect::<Result<Vec<_>, _>>();
            state.active.remove(&identity);
            Ok(JsonValue::Array(result?))
        }
        // JSON has no tuple type; preserve tuple element order as an
        // array while retaining the tuple representation inside the VM.
        Value::Tuple(tuple) => {
            let identity = Gc::as_ptr(tuple) as usize;
            if !state.active.insert(identity) {
                return Ok(JsonValue::Null);
            }
            let result = tuple
                .borrow()
                .elements
                .iter()
                .map(|value| value_to_json(value, depth + 1, state))
                .collect::<Result<Vec<_>, _>>();
            state.active.remove(&identity);
            Ok(JsonValue::Array(result?))
        }
        Value::Object(obj) | Value::Struct(obj) => {
            let identity = Gc::as_ptr(obj) as usize;
            if !state.active.insert(identity) {
                return Ok(JsonValue::Null);
            }
            let mut entries: Vec<_> = obj
                .borrow()
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            entries.sort_unstable_by(|(left, _), (right, _)| left.cmp(right));
            let result = entries
                .into_iter()
                .map(|(key, value)| {
                    value_to_json(&value, depth + 1, state).map(|value| (key, value))
                })
                .collect::<Result<Vec<_>, _>>();
            state.active.remove(&identity);
            let mut map = Map::new();
            for (key, value) in result? {
                map.insert(key, value);
            }
            Ok(JsonValue::Object(map))
        }
        // Interfaces, functions, closures, fibers, and channels can't be
        // serialized to JSON without exposing opaque runtime state.
        Value::Interface(_) => Ok(JsonValue::Null),
        _ => Ok(JsonValue::Null),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::Runtime;

    #[test]
    fn malformed_json_reports_parse_error() {
        let error = Runtime::new().json_parse("{").unwrap_err();
        assert!(
            error.starts_with("JSON parse error:"),
            "unexpected error: {error}"
        );
    }

    #[test]
    fn nested_json_round_trips() {
        let runtime = Runtime::new();
        let value = runtime
            .json_parse(r#"{"outer":{"items":[1,true,"ok"]}}"#)
            .expect("valid JSON");
        assert_eq!(
            runtime.json_stringify(&value),
            r#"{"outer":{"items":[1,true,"ok"]}}"#
        );
    }

    #[test]
    fn resource_preflight_rejects_depth_and_node_boundaries() {
        let too_deep = format!(
            "{}0{}",
            "[".repeat(MAX_JSON_DEPTH + 1),
            "]".repeat(MAX_JSON_DEPTH + 1)
        );
        assert_eq!(
            check_json_resources(&too_deep),
            Err(JsonResourceError::Resource)
        );
        assert!(matches!(
            Runtime::new().json_parse(&too_deep),
            Err(error) if error == JSON_RESOURCE_LIMIT_ERROR
        ));

        let too_many_nodes = format!(
            "[{}]",
            (0..=MAX_JSON_NODES).map(|_| "0,").collect::<String>()
        );
        assert_eq!(
            check_json_resources(&too_many_nodes),
            Err(JsonResourceError::Resource)
        );
    }

    #[test]
    fn stringify_cycles_unsupported_and_nonfinite_values_as_null() {
        let runtime = Runtime::new();
        let array = Gc::new(GcCell::new(Vec::new()));
        array.borrow_mut().push(Value::Array(array.clone()));
        assert_eq!(runtime.json_stringify(&Value::Array(array)), "[null]");
        assert_eq!(runtime.json_stringify(&Value::Function(1)), "null");
        assert_eq!(runtime.json_stringify(&Value::Float(f64::NAN)), "null");
    }

    #[test]
    fn stringify_checks_output_size() {
        let value = Value::String(Rc::new("x".repeat(MAX_JSON_OUTPUT_BYTES + 1)));
        assert_eq!(Runtime::new().json_stringify(&value), "null");
    }
}
