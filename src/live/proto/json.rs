//! Messages as JSON.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Map, Value as Json, json};

use super::{Kind, MAX_DEPTH, Message, ProtoError, Value, camel, enum_text, schema};

impl std::fmt::Debug for Message {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.name(), self.to_json())
    }
}

impl Message {
    /// The message as Protocol Buffers' JSON: names like `xNm`, 64-bit numbers as text,
    /// enumerations by name, unset fields left out. An `Any` whose type is not known, or that is
    /// nested deeper than KiCad's are, keeps its bytes in `value`.
    pub fn to_json(&self) -> Json {
        self.to_json_at(0)
    }

    /// Each `Any` is decoded on its own, so `depth` counts the levels through all of them.
    fn to_json_at(&self, depth: usize) -> Json {
        match self.name() {
            "google.protobuf.Any" => {
                let mut out = match self.unpack().filter(|_| depth < MAX_DEPTH) {
                    Some(m) => m.to_json_at(depth + 1),
                    None => self.members_to_json(depth),
                };
                if let Json::Object(members) = &mut out {
                    members.remove("typeUrl");
                    if !self.text("type_url").is_empty() {
                        members.insert("@type".into(), json!(self.text("type_url")));
                    }
                }
                out
            }
            "google.protobuf.FieldMask" => {
                let paths: Vec<_> = self.texts("paths").into_iter().map(camel).collect();
                json!(paths.join(","))
            }
            _ => self.members_to_json(depth),
        }
    }

    fn members_to_json(&self, depth: usize) -> Json {
        let mut out = Map::new();
        for (&number, values) in &self.fields {
            let Some(field) = self.schema().by_number(number) else {
                continue;
            };
            let value = match field.kind {
                Kind::Message(t) if schema().types[t].map => {
                    let entries = values.iter().filter_map(Value::as_message);
                    Json::Object(entries.map(|e| e.entry_to_json(depth)).collect())
                }
                kind if field.repeated => values
                    .iter()
                    .map(|v| value_to_json(kind, v, depth))
                    .collect(),
                kind => values
                    .last()
                    .map_or(Json::Null, |v| value_to_json(kind, v, depth)),
            };
            out.insert(camel(field.name), value);
        }
        Json::Object(out)
    }

    /// A map's entry as a member of an object.
    fn entry_to_json(&self, depth: usize) -> (String, Json) {
        let field = self.field("key");
        let key = match self.list("key").last() {
            Some(v) => value_to_json(field.kind, v, depth),
            None if field.kind == Kind::Text => json!(""),
            None => json!(0),
        };
        let key = key.as_str().map_or_else(|| key.to_string(), str::to_owned);
        let field = self.field("value");
        let value = match (self.list("value").last(), field.kind) {
            (Some(v), kind) => value_to_json(kind, v, depth),
            (None, Kind::Text) => json!(""),
            (None, Kind::Message(_)) => json!({}),
            (None, _) => json!(0),
        };
        (key, value)
    }

    /// Reads a message of type `name` from the JSON [`Message::to_json`] writes. Field names may
    /// also be KiCad's own, such as `x_nm`.
    ///
    /// # Errors
    /// When the type or a member is not known, or a value does not fit. The error names it.
    pub fn from_json(name: &str, json: &Json) -> Result<Self, ProtoError> {
        let mut m = Self::find(name).ok_or_else(|| ProtoError {
            message: name.into(),
            reason: "this version does not know the message".into(),
        })?;
        m.merge_json(json)?;
        Ok(m)
    }

    /// Sets the members `json` has and leaves the others: nested messages are changed member by
    /// member, lists are replaced and `null` clears a field.
    ///
    /// # Errors
    /// As [`Message::from_json`]. The message may be changed in part then.
    pub fn merge_json(&mut self, json: &Json) -> Result<(), ProtoError> {
        if self.name() == "google.protobuf.FieldMask" {
            let paths = json.as_str().ok_or_else(|| self.wrong("expects text"))?;
            self.fields.clear();
            for path in paths.split(',').filter(|p| !p.is_empty()) {
                self.push("paths", snake(path));
            }
            return Ok(());
        }
        let members = json
            .as_object()
            .ok_or_else(|| self.wrong(format!("expects an object, not {json}")))?;
        if self.name() == "google.protobuf.Any" {
            if members.is_empty() {
                // What an empty `Any` is written as.
                return Ok(());
            }
            let url = members.get("@type").and_then(Json::as_str);
            let url = url.ok_or_else(|| self.wrong("needs the member @type"))?;
            let name = url.rsplit('/').next().unwrap_or_default();
            let mut rest = members.clone();
            rest.remove("@type");
            // An `Any` in an `Any` stays packed, as in `unpack`.
            if let Some(m) = Self::find(name).filter(|m| m.ty != self.ty) {
                // The same type is changed, another one replaces it.
                let mut m = self.unpack().filter(|old| old.ty == m.ty).unwrap_or(m);
                m.merge_json(&Json::Object(rest))?;
                *self = m.pack();
                self.set("type_url", url);
                return Ok(());
            }
            self.set("type_url", url);
            let bytes = rest.get("value").and_then(Json::as_str).unwrap_or_default();
            let bytes = BASE64.decode(bytes);
            self.set(
                "value",
                bytes.map_err(|_| self.wrong("value is not base64"))?,
            );
            return Ok(());
        }
        for (name, json) in members {
            let field = self.schema().by_name(name).ok_or_else(|| {
                let names: Vec<_> = self.schema().fields.iter().map(|f| camel(f.name)).collect();
                self.wrong(format!("has no field {name}; it has {}", names.join(", ")))
            })?;
            if json.is_null() {
                self.fields.remove(&field.number);
                continue;
            }
            match field.kind {
                Kind::Message(t) if schema().types[t].map => {
                    let entries = json
                        .as_object()
                        .ok_or_else(|| self.wrong(format!("{name} expects an object")))?;
                    let mut values = Vec::new();
                    for (k, v) in entries {
                        let mut entry = Self::empty(t);
                        let key = entry.field("key");
                        let k = match key.kind {
                            Kind::Text => json!(k),
                            _ => serde_json::from_str(k).unwrap_or(Json::Null),
                        };
                        entry.merge_json(&json!({ "key": k, "value": v }))?;
                        values.push(Value::Message(entry));
                    }
                    self.fields.insert(field.number, values);
                }
                kind if field.repeated => {
                    let items = json
                        .as_array()
                        .ok_or_else(|| self.wrong(format!("{name} expects a list")))?;
                    let values = items
                        .iter()
                        .map(|v| self.value_from_json(name, kind, v, None))
                        .collect::<Result<Vec<_>, _>>()?;
                    if values.is_empty() {
                        self.fields.remove(&field.number);
                    } else {
                        self.fields.insert(field.number, values);
                    }
                }
                kind => {
                    let old = self.fields.get(&field.number).and_then(|v| v.last());
                    let old = old.and_then(Value::as_message).cloned();
                    let value = self.value_from_json(name, kind, json, old)?;
                    self.put(field, value);
                }
            }
        }
        Ok(())
    }

    fn value_from_json(
        &self,
        name: &str,
        kind: Kind,
        json: &Json,
        old: Option<Message>,
    ) -> Result<Value, ProtoError> {
        let whole = || match json {
            Json::String(s) => s.parse::<i128>().ok(),
            Json::Number(n) => n
                .as_i64()
                .map(i128::from)
                .or_else(|| n.as_u64().map(i128::from))
                .or_else(|| {
                    let v = n.as_f64()?;
                    (v.fract() == 0.0 && v.abs() < 9e15).then_some(v as i128)
                }),
            _ => None,
        };
        let value = match kind {
            Kind::Message(t) => {
                let mut m = old.unwrap_or_else(|| Self::empty(t));
                m.merge_json(json)?;
                Some(Value::Message(m))
            }
            Kind::Double | Kind::Float => match json {
                Json::Number(n) => n.as_f64(),
                Json::String(s) => s.parse().ok(),
                _ => None,
            }
            .map(Value::Number),
            Kind::Bool => json.as_bool().map(Value::Bool),
            Kind::Text => json.as_str().map(Value::from),
            Kind::Bytes => json
                .as_str()
                .and_then(|s| BASE64.decode(s).ok())
                .map(Value::Bytes),
            Kind::Enum(e) => {
                let value = match json.as_str() {
                    Some(text) => Value::from(text).fit(kind),
                    None => whole().and_then(|v| i32::try_from(v).ok()).map(Value::Enum),
                };
                return value.ok_or_else(|| {
                    let names: Vec<_> = schema().enums[e].values.iter().map(|v| v.1).collect();
                    let names = names.join(", ");
                    self.wrong(format!("{name} cannot be {json}; it is one of {names}"))
                });
            }
            Kind::Uint | Kind::Uint32 => whole()
                .and_then(|v| u64::try_from(v).ok())
                .and_then(|v| Value::Uint(v).fit(kind)),
            Kind::Int | Kind::Int32 | Kind::Sint | Kind::Sint32 => whole()
                .and_then(|v| i64::try_from(v).ok())
                .and_then(|v| Value::Int(v).fit(kind)),
        };
        value.ok_or_else(|| self.wrong(format!("{name} cannot be {json}")))
    }
}

/// `xNm` as `x_nm`.
fn snake(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    for c in name.chars() {
        if c.is_ascii_uppercase() {
            out.push('_');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

fn value_to_json(kind: Kind, value: &Value, depth: usize) -> Json {
    match value {
        Value::Int(v) if matches!(kind, Kind::Int32 | Kind::Sint32) => json!(v),
        Value::Uint(v) if kind == Kind::Uint32 => json!(v),
        Value::Int(v) => json!(v.to_string()),
        Value::Uint(v) => json!(v.to_string()),
        Value::Number(v) if v.is_nan() => json!("NaN"),
        Value::Number(v) if v.is_infinite() => {
            json!(if *v > 0.0 { "Infinity" } else { "-Infinity" })
        }
        Value::Number(v) => json!(v),
        Value::Bool(v) => json!(v),
        Value::Text(v) => json!(v),
        Value::Bytes(v) => json!(BASE64.encode(v)),
        Value::Enum(v) => match kind {
            Kind::Enum(e) if schema().enums[e].values.iter().any(|(n, _)| n == v) => {
                json!(enum_text(e, *v))
            }
            _ => json!(v),
        },
        Value::Message(m) => m.to_json_at(depth + 1),
    }
}

/// Describes a message for someone who has to write its JSON: every field with its type, and the
/// messages and enumerations it uses, `depth` levels down.
pub fn describe(name: &str, depth: usize) -> Option<Json> {
    let start = Message::find(name)?.ty;
    let (mut messages, mut enums) = (Map::new(), Map::new());
    let mut todo = vec![(start, 0)];
    while let Some((t, level)) = todo.pop() {
        let ty = &schema().types[t];
        if messages.contains_key(ty.name) {
            continue;
        }
        let mut fields = Map::new();
        for f in &ty.fields {
            let kind = match f.kind {
                Kind::Double | Kind::Float => "number",
                Kind::Int32 | Kind::Uint32 | Kind::Sint32 => "integer",
                Kind::Int | Kind::Uint | Kind::Sint => "integer as text",
                Kind::Bool => "boolean",
                Kind::Text => "text",
                Kind::Bytes => "base64",
                Kind::Message(m) => {
                    if level < depth {
                        todo.insert(0, (m, level + 1));
                    }
                    schema().types[m].name
                }
                Kind::Enum(e) => {
                    let e = &schema().enums[e];
                    let values: Vec<_> = e.values.iter().map(|v| v.1).collect();
                    enums.insert(e.name.into(), json!(values));
                    e.name
                }
            };
            let mut text = kind.to_owned();
            if f.repeated {
                text = format!("list of {text}");
            }
            if let Some(oneof) = f.oneof {
                text = format!("{text}; one of {oneof}");
            }
            fields.insert(camel(f.name), json!(text));
        }
        messages.insert(ty.name.into(), Json::Object(fields));
    }
    Some(json!({ "type": schema().types[start].name, "messages": messages, "enums": enums }))
}
