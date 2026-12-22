//! The messages of KiCad's API, described by data instead of one Rust type each.
//!
//! `schema.txt` lists every message, field and enumeration. [`Message`] reads and writes any of
//! them as Protocol Buffers and as the JSON that Protocol Buffers defines, which is what agents
//! and KiCad's Python binding exchange. Fields this version does not know are kept and sent back,
//! so changing one property of an item never drops what a newer KiCad stores beside it.
//!
//! Names lack the common `kiapi.`: `board.types.Track` is `kiapi.board.types.Track`. A path such
//! as `start.x_nm` reaches into nested messages.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::OnceLock;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Map, Value as Json, json};

/// What precedes a message's name in an `Any`.
const URL: &str = "type.googleapis.com/";
/// The part of every name that is left out here.
const ROOT: &str = "kiapi.";
/// Deepest nesting of messages read. KiCad's stay below 20.
const MAX_DEPTH: usize = 64;

/// Data that does not fit KiCad's messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtoError {
    /// The message the data was meant for.
    pub message: String,
    /// What is wrong, naming the field.
    pub reason: String,
}

impl fmt::Display for ProtoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.message, self.reason)
    }
}

impl std::error::Error for ProtoError {}

impl From<ProtoError> for super::ApiError {
    fn from(e: ProtoError) -> Self {
        Self::Invalid(e.to_string())
    }
}

/// The type of one field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Double,
    Float,
    Int,
    /// A 32-bit signed number.
    Int32,
    Uint,
    Uint32,
    /// Zigzag-encoded.
    Sint,
    /// A 32-bit number, zigzag-encoded.
    Sint32,
    Bool,
    Text,
    Bytes,
    Message(usize),
    Enum(usize),
}

impl Kind {
    /// The wire type of one value.
    fn wire(self) -> u8 {
        match self {
            Self::Double => 1,
            Self::Float => 5,
            Self::Text | Self::Bytes | Self::Message(_) => 2,
            _ => 0,
        }
    }
}

#[derive(Debug)]
struct Field {
    number: u32,
    name: &'static str,
    kind: Kind,
    repeated: bool,
    /// Whether an unset field differs from one that holds the default.
    presence: bool,
    oneof: Option<&'static str>,
}

#[derive(Debug)]
struct Type {
    name: &'static str,
    /// An entry of a map, which JSON writes as a member of an object.
    map: bool,
    /// Ordered by number.
    fields: Vec<Field>,
}

impl Type {
    fn by_number(&self, number: u32) -> Option<&Field> {
        let at = self.fields.binary_search_by_key(&number, |f| f.number);
        at.ok().map(|i| &self.fields[i])
    }

    /// Finds a field by its name or its JSON name.
    fn by_name(&self, name: &str) -> Option<&Field> {
        self.fields
            .iter()
            .find(|f| f.name == name)
            .or_else(|| self.fields.iter().find(|f| camel(f.name) == name))
    }
}

#[derive(Debug)]
struct Enum {
    name: &'static str,
    values: Vec<(i32, &'static str)>,
}

struct Schema {
    types: Vec<Type>,
    enums: Vec<Enum>,
    names: HashMap<&'static str, usize>,
}

fn schema() -> &'static Schema {
    static SCHEMA: OnceLock<Schema> = OnceLock::new();
    SCHEMA.get_or_init(|| Schema::parse(include_str!("schema.txt")))
}

/// Protocol Buffers' own messages that KiCad uses.
const WELL_KNOWN: &str = "message google.protobuf.Any\n1 type_url string\n2 value bytes\n\
                          message google.protobuf.Empty\n\
                          message google.protobuf.FieldMask\n1 *paths string\n";

impl Schema {
    fn parse(text: &'static str) -> Self {
        let lines = || WELL_KNOWN.lines().chain(text.lines());
        let (mut names, mut enum_names) = (HashMap::new(), HashMap::new());
        for line in lines() {
            match line.split_once(' ') {
                Some(("message" | "map", name)) => {
                    names.insert(name, names.len());
                }
                Some(("enum", name)) => {
                    enum_names.insert(name, enum_names.len());
                }
                _ => {}
            }
        }
        let (mut types, mut enums) = (Vec::<Type>::new(), Vec::<Enum>::new());
        for line in lines() {
            let mut words = line.split(' ');
            let (Some(first), Some(second)) = (words.next(), words.next()) else {
                continue;
            };
            match first {
                "message" | "map" => types.push(Type {
                    name: second,
                    map: first == "map",
                    fields: Vec::new(),
                }),
                "enum" => enums.push(Enum {
                    name: second,
                    values: Vec::new(),
                }),
                _ => {
                    let Ok(number) = first.parse::<i32>() else {
                        continue;
                    };
                    let Some(kind) = words.next() else {
                        if let Some(e) = enums.last_mut() {
                            e.values.push((number, second));
                        }
                        continue;
                    };
                    let kind = match kind {
                        "double" => Kind::Double,
                        "float" => Kind::Float,
                        "int64" => Kind::Int,
                        "int32" => Kind::Int32,
                        "uint64" => Kind::Uint,
                        "uint32" => Kind::Uint32,
                        "sint64" => Kind::Sint,
                        "sint32" => Kind::Sint32,
                        "bool" => Kind::Bool,
                        "string" => Kind::Text,
                        "bytes" => Kind::Bytes,
                        name => match names.get(name) {
                            Some(&i) => Kind::Message(i),
                            None => Kind::Enum(enum_names[name]),
                        },
                    };
                    let name = second.trim_start_matches(['*', '?']);
                    let oneof = words.next();
                    if let Some(t) = types.last_mut() {
                        t.fields.push(Field {
                            number: number.unsigned_abs(),
                            name,
                            kind,
                            repeated: second.starts_with('*'),
                            presence: second.starts_with('?')
                                || oneof.is_some()
                                || matches!(kind, Kind::Message(_)),
                            oneof,
                        });
                    }
                }
            }
        }
        Self {
            types,
            enums,
            names,
        }
    }
}

/// `x_nm` as `xNm`.
fn camel(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut upper = false;
    for c in name.chars() {
        if c == '_' {
            upper = true;
        } else if std::mem::take(&mut upper) {
            out.push(c.to_ascii_uppercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// One value of a field.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// A signed number.
    Int(i64),
    /// An unsigned number.
    Uint(u64),
    /// A number with a fraction.
    Number(f64),
    /// A flag.
    Bool(bool),
    /// Text.
    Text(String),
    /// Bytes.
    Bytes(Vec<u8>),
    /// The number of an enumeration's value. Set it by name with [`Value::Text`].
    Enum(i32),
    /// A nested message.
    Message(Message),
}

impl From<i64> for Value {
    fn from(v: i64) -> Self {
        Self::Int(v)
    }
}
impl From<i32> for Value {
    fn from(v: i32) -> Self {
        Self::Int(v.into())
    }
}
impl From<f64> for Value {
    fn from(v: f64) -> Self {
        Self::Number(v)
    }
}
impl From<bool> for Value {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}
impl From<&str> for Value {
    fn from(v: &str) -> Self {
        Self::Text(v.into())
    }
}
impl From<String> for Value {
    fn from(v: String) -> Self {
        Self::Text(v)
    }
}
impl From<Vec<u8>> for Value {
    fn from(v: Vec<u8>) -> Self {
        Self::Bytes(v)
    }
}
impl From<Message> for Value {
    fn from(v: Message) -> Self {
        Self::Message(v)
    }
}

impl Value {
    /// The nested message, if it is one.
    pub fn as_message(&self) -> Option<&Message> {
        match self {
            Self::Message(m) => Some(m),
            _ => None,
        }
    }

    /// The text, if it is text.
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text(t) => Some(t),
            _ => None,
        }
    }

    /// The value in a few words for an error.
    fn shown(&self) -> String {
        match self {
            Self::Text(text) => text.clone(),
            Self::Message(m) => m.name().to_owned(),
            Self::Bytes(b) => format!("{} bytes", b.len()),
            value => format!("{value:?}"),
        }
    }

    /// Whether it is what Protocol Buffers leaves out.
    fn is_default(&self) -> bool {
        match self {
            Self::Int(v) => *v == 0,
            Self::Uint(v) => *v == 0,
            Self::Number(v) => v.to_bits() == 0,
            Self::Bool(v) => !v,
            Self::Text(v) => v.is_empty(),
            Self::Bytes(v) => v.is_empty(),
            Self::Enum(v) => *v == 0,
            Self::Message(_) => false,
        }
    }

    /// The value as `kind` stores it. `None` when it does not fit.
    fn fit(self, kind: Kind) -> Option<Self> {
        Some(match (kind, self) {
            (Kind::Int | Kind::Sint, Self::Int(v)) => Self::Int(v),
            (Kind::Int | Kind::Sint, Self::Uint(v)) => Self::Int(i64::try_from(v).ok()?),
            (Kind::Int32 | Kind::Sint32, Self::Int(v)) => Self::Int(i32::try_from(v).ok()?.into()),
            (Kind::Uint, Self::Int(v)) => Self::Uint(u64::try_from(v).ok()?),
            (Kind::Uint, Self::Uint(v)) => Self::Uint(v),
            (Kind::Uint32, Self::Int(v)) => Self::Uint(u32::try_from(v).ok()?.into()),
            (Kind::Uint32, Self::Uint(v)) => Self::Uint(u32::try_from(v).ok()?.into()),
            (Kind::Double | Kind::Float, Self::Number(v)) => Self::Number(v),
            (Kind::Double | Kind::Float, Self::Int(v)) => Self::Number(v as f64),
            (Kind::Bool, Self::Bool(v)) => Self::Bool(v),
            (Kind::Text, Self::Text(v)) => Self::Text(v),
            (Kind::Bytes, Self::Bytes(v)) => Self::Bytes(v),
            (Kind::Enum(_), Self::Enum(v)) => Self::Enum(v),
            (Kind::Enum(_), Self::Int(v)) => Self::Enum(i32::try_from(v).ok()?),
            (Kind::Enum(e), Self::Text(v)) => {
                let values = &schema().enums[e].values;
                let named = values.iter().find(|(_, n)| *n == v).map(|(n, _)| *n);
                // A value without a name here is given as its number, so that it goes back too.
                Self::Enum(named.or_else(|| v.parse().ok())?)
            }
            (Kind::Message(t), Self::Message(m)) if m.ty == t => Self::Message(m),
            (Kind::Message(t), Self::Message(m))
                if schema().types[t].name == "google.protobuf.Any" =>
            {
                Self::Message(m.pack())
            }
            _ => return None,
        })
    }
}

/// One message of KiCad's API. The [module](self) says how it is described.
#[derive(Clone, PartialEq)]
pub struct Message {
    ty: usize,
    fields: BTreeMap<u32, Vec<Value>>,
    /// Fields the schema does not know, as they came.
    unknown: Vec<u8>,
}

impl fmt::Debug for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.name(), self.to_json())
    }
}

impl Message {
    /// An empty message, such as `board.types.Track`; the full name works too. `None` when KiCad's
    /// API, as this version knows it, has no message of that name.
    pub fn find(name: &str) -> Option<Self> {
        let name = name.strip_prefix(ROOT).unwrap_or(name);
        let ty = *schema().names.get(name)?;
        Some(Self::empty(ty))
    }

    /// [`Message::find`] for a name written in code.
    ///
    /// # Panics
    /// When there is no such message.
    pub fn new(name: &str) -> Self {
        Self::find(name).unwrap_or_else(|| panic!("KiCad's API has no message {name}"))
    }

    fn empty(ty: usize) -> Self {
        Self {
            ty,
            fields: BTreeMap::new(),
            unknown: Vec::new(),
        }
    }

    fn schema(&self) -> &'static Type {
        &schema().types[self.ty]
    }

    /// The message's name, without `kiapi.`.
    pub fn name(&self) -> &'static str {
        self.schema().name
    }

    /// The last part of the name: `Track`.
    pub fn kind(&self) -> &'static str {
        self.name().rsplit('.').next().unwrap_or_default()
    }

    /// Whether messages of this type can have a value at `path`.
    pub fn has_field(&self, path: &str) -> bool {
        let mut ty = Some(self.schema());
        path.split('.').all(|name| {
            let field = ty.and_then(|t| t.by_name(name));
            ty = match field.map(|f| f.kind) {
                Some(Kind::Message(t)) => Some(&schema().types[t]),
                _ => None,
            };
            field.is_some()
        })
    }

    fn field(&self, name: &str) -> &'static Field {
        self.schema()
            .by_name(name)
            .unwrap_or_else(|| panic!("{} has no field {name}", self.name()))
    }

    /// The values at `path`: none when unset, several when the field repeats.
    ///
    /// # Panics
    /// When a message on the path has no such field. The other readers and [`Message::set`] do the
    /// same: paths are written in code. Data from outside goes through [`Message::from_json`].
    pub fn list(&self, path: &str) -> &[Value] {
        let (first, rest) = match path.split_once('.') {
            Some((first, rest)) => (first, Some(rest)),
            None => (path, None),
        };
        let values = self.fields.get(&self.field(first).number);
        match rest {
            None => values.map_or(&[], Vec::as_slice),
            Some(rest) => values
                .and_then(|v| v.last()?.as_message())
                .map_or(&[], |m| m.list(rest)),
        }
    }

    /// The nested messages at `path`.
    pub fn messages(&self, path: &str) -> impl Iterator<Item = &Message> {
        self.list(path).iter().filter_map(Value::as_message)
    }

    /// The nested message at `path`.
    pub fn message(&self, path: &str) -> Option<&Message> {
        self.list(path).last()?.as_message()
    }

    /// Whether `path` is set.
    pub fn has(&self, path: &str) -> bool {
        !self.list(path).is_empty()
    }

    /// The text at `path`; empty when unset.
    pub fn text(&self, path: &str) -> &str {
        self.list(path)
            .last()
            .and_then(Value::as_text)
            .unwrap_or_default()
    }

    /// The texts of a repeated field.
    pub fn texts(&self, path: &str) -> Vec<&str> {
        self.list(path).iter().filter_map(Value::as_text).collect()
    }

    /// The whole number at `path`, or an enumeration's number; 0 when unset.
    pub fn int(&self, path: &str) -> i64 {
        match self.list(path).last() {
            Some(Value::Int(v)) => *v,
            Some(Value::Uint(v)) => i64::try_from(*v).unwrap_or(i64::MAX),
            Some(Value::Enum(v)) => (*v).into(),
            _ => 0,
        }
    }

    /// The number at `path`; 0 when unset.
    pub fn number(&self, path: &str) -> f64 {
        match self.list(path).last() {
            Some(Value::Number(v)) => *v,
            Some(Value::Int(v)) => *v as f64,
            Some(Value::Uint(v)) => *v as f64,
            _ => 0.0,
        }
    }

    /// The flag at `path`; false when unset.
    pub fn flag(&self, path: &str) -> bool {
        matches!(self.list(path).last(), Some(Value::Bool(true)))
    }

    /// The names of an enumeration's values at `path`. A value this version does not know is its
    /// number.
    pub fn enums(&self, path: &str) -> Vec<String> {
        let kind = self.kind_at(path);
        self.list(path)
            .iter()
            .filter_map(|v| match (kind, v) {
                (Kind::Enum(e), Value::Enum(v)) => Some(enum_text(e, *v)),
                _ => None,
            })
            .collect()
    }

    /// The name of the enumeration's value at `path`; the name of 0 when unset.
    pub fn enumeration(&self, path: &str) -> String {
        self.enums(path)
            .pop()
            .unwrap_or_else(|| match self.kind_at(path) {
                Kind::Enum(e) => enum_text(e, 0),
                _ => String::new(),
            })
    }

    fn kind_at(&self, path: &str) -> Kind {
        let mut ty = self.schema();
        let mut kind = Kind::Bool;
        for name in path.split('.') {
            kind = ty
                .by_name(name)
                .unwrap_or_else(|| panic!("{} has no field {name}", ty.name))
                .kind;
            if let Kind::Message(t) = kind {
                ty = &schema().types[t];
            }
        }
        kind
    }

    /// Sets `path`, making the messages on the way. An enumeration takes its value's name. The
    /// other members of a choice are cleared.
    ///
    /// # Panics
    /// When a message on the path has no such field or the value does not fit it.
    pub fn set(&mut self, path: &str, value: impl Into<Value>) -> &mut Self {
        let (parent, field) = self.enter(path);
        let value = value.into();
        let shown = value.shown();
        let value = value
            .fit(field.kind)
            .unwrap_or_else(|| panic!("{} cannot hold {shown} in {path}", parent.name()));
        parent.put(field, value);
        self
    }

    /// [`Message::set`] in a chain.
    #[must_use]
    pub fn with(mut self, path: &str, value: impl Into<Value>) -> Self {
        self.set(path, value);
        self
    }

    /// [`Message::set`] in a chain for a value from outside, such as the name of a layer the user
    /// typed.
    ///
    /// # Errors
    /// When there is no such field or the value does not fit it.
    pub fn try_with(mut self, path: &str, value: impl Into<Value>) -> Result<Self, ProtoError> {
        let value = self.fitting(path, value.into())?;
        self.set(path, value);
        Ok(self)
    }

    /// [`Message::with_all`] for values from outside.
    ///
    /// # Errors
    /// As [`Message::try_with`].
    pub fn try_with_all<V: Into<Value>>(
        mut self,
        path: &str,
        values: impl IntoIterator<Item = V>,
    ) -> Result<Self, ProtoError> {
        for value in values {
            let value = self.fitting(path, value.into())?;
            self.push(path, value);
        }
        Ok(self)
    }

    /// The value as the field at `path` stores it.
    fn fitting(&self, path: &str, value: Value) -> Result<Value, ProtoError> {
        if !self.has_field(path) {
            return Err(self.wrong(format!("has no field {path}")));
        }
        let kind = self.kind_at(path);
        let shown = value.shown();
        value.fit(kind).ok_or_else(|| {
            let wanted = match kind {
                Kind::Enum(e) => schema().enums[e].name,
                Kind::Message(t) => schema().types[t].name,
                _ => path,
            };
            self.wrong(format!("{shown} is no {wanted}"))
        })
    }

    /// Adds a value to the repeated field at `path`.
    ///
    /// # Panics
    /// As [`Message::set`].
    pub fn push(&mut self, path: &str, value: impl Into<Value>) -> &mut Self {
        let (parent, field) = self.enter(path);
        let value = value.into().fit(field.kind);
        let value = value.unwrap_or_else(|| panic!("{path} cannot hold this value"));
        parent.fields.entry(field.number).or_default().push(value);
        self
    }

    /// [`Message::push`] for every value.
    #[must_use]
    pub fn with_all<V: Into<Value>>(
        mut self,
        path: &str,
        values: impl IntoIterator<Item = V>,
    ) -> Self {
        for v in values {
            self.push(path, v);
        }
        self
    }

    /// Clears `path`.
    ///
    /// # Panics
    /// As [`Message::set`].
    pub fn clear(&mut self, path: &str) -> &mut Self {
        if let Some((parent, name)) = path.rsplit_once('.') {
            if let Some(m) = self.message_mut(parent) {
                m.clear(name);
            }
        } else {
            self.fields.remove(&self.field(path).number);
        }
        self
    }

    /// The nested message at `path`, to change it. `None` when unset.
    pub fn message_mut(&mut self, path: &str) -> Option<&mut Message> {
        self.messages_mut(path).last()
    }

    /// The nested messages at `path`, to change them.
    pub fn messages_mut<'a>(
        &'a mut self,
        path: &str,
    ) -> Box<dyn DoubleEndedIterator<Item = &'a mut Message> + 'a> {
        let (first, rest) = match path.split_once('.') {
            Some((first, rest)) => (first, Some(rest.to_owned())),
            None => (path, None),
        };
        let number = self.field(first).number;
        let mut values = self
            .fields
            .get_mut(&number)
            .into_iter()
            .flatten()
            .filter_map(|v| match v {
                Value::Message(m) => Some(m),
                _ => None,
            });
        match rest {
            None => Box::new(values),
            Some(rest) => match values.next_back() {
                Some(m) => m.messages_mut(&rest),
                None => Box::new(std::iter::empty()),
            },
        }
    }

    /// Calls `f` with every nested message, one level down, and its field's name.
    pub fn each_message(&mut self, f: &mut dyn FnMut(&'static str, &mut Message)) {
        let ty = self.schema();
        for (&number, values) in &mut self.fields {
            let Some(field) = ty.by_number(number) else {
                continue;
            };
            for value in values {
                if let Value::Message(m) = value {
                    f(field.name, m);
                }
            }
        }
    }

    /// The message that holds the last field of `path`, made when missing, and that field.
    fn enter(&mut self, path: &str) -> (&mut Self, &'static Field) {
        let Some((first, rest)) = path.split_once('.') else {
            let field = self.field(path);
            return (self, field);
        };
        let field = self.field(first);
        let Kind::Message(ty) = field.kind else {
            panic!("{}.{first} is not a message", self.name())
        };
        if !self.fields.contains_key(&field.number) {
            self.put(field, Value::Message(Self::empty(ty)));
        }
        match self
            .fields
            .get_mut(&field.number)
            .and_then(|v| v.last_mut())
        {
            Some(Value::Message(m)) => m.enter(rest),
            _ => unreachable!("a message field holds messages"),
        }
    }

    /// Stores a value that fits the field.
    fn put(&mut self, field: &Field, value: Value) {
        if let Some(oneof) = field.oneof {
            for other in &self.schema().fields {
                if other.oneof == Some(oneof) {
                    self.fields.remove(&other.number);
                }
            }
        }
        if !field.presence && value.is_default() {
            self.fields.remove(&field.number);
        } else {
            self.fields.insert(field.number, vec![value]);
        }
    }

    // ---- Protocol Buffers ----

    /// Reads a message of type `name`.
    ///
    /// # Errors
    /// When the type is not known or the bytes are not a message.
    pub fn decode(name: &str, bytes: &[u8]) -> Result<Self, ProtoError> {
        let mut m = Self::find(name).ok_or_else(|| ProtoError {
            message: name.into(),
            reason: "this version does not know the message".into(),
        })?;
        m.merge(bytes, 0).ok_or_else(|| ProtoError {
            message: name.into(),
            reason: "the data is damaged".into(),
        })?;
        Ok(m)
    }

    fn merge(&mut self, bytes: &[u8], depth: usize) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        let ty = self.schema();
        let mut rest = bytes;
        while !rest.is_empty() {
            let before = rest;
            let key = varint(&mut rest)?;
            let number = u32::try_from(key >> 3).ok()?;
            let wire = (key & 7) as u8;
            let body = match wire {
                0 => {
                    let start = rest;
                    varint(&mut rest)?;
                    &start[..start.len() - rest.len()]
                }
                1 => take(&mut rest, 8)?,
                2 => {
                    let n = varint(&mut rest)?;
                    take(&mut rest, usize::try_from(n).ok()?)?
                }
                5 => take(&mut rest, 4)?,
                _ => return None,
            };
            let field = ty.by_number(number);
            let known = match field {
                Some(f) if f.kind.wire() == wire => self.read(f, body, depth)?,
                // Repeated numbers come in one block.
                Some(f) if f.repeated && wire == 2 && f.kind.wire() != 2 => {
                    let mut block = body;
                    let mut values = Vec::new();
                    while !block.is_empty() {
                        let start = block;
                        match f.kind.wire() {
                            0 => {
                                varint(&mut block)?;
                            }
                            1 => {
                                take(&mut block, 8)?;
                            }
                            _ => {
                                take(&mut block, 4)?;
                            }
                        }
                        values.push(scalar(f.kind, &start[..start.len() - block.len()])?);
                    }
                    self.fields.entry(f.number).or_default().extend(values);
                    true
                }
                // A field whose type changed is as good as unknown.
                _ => false,
            };
            if !known {
                self.unknown
                    .extend_from_slice(&before[..before.len() - rest.len()]);
            }
        }
        Some(())
    }

    fn read(&mut self, field: &Field, body: &[u8], depth: usize) -> Option<bool> {
        let value = if let Kind::Message(t) = field.kind {
            // A message sent in parts is merged.
            let mut m = match self.fields.get_mut(&field.number).map(Vec::pop) {
                Some(Some(Value::Message(m))) if !field.repeated => m,
                Some(Some(other)) => {
                    self.fields.get_mut(&field.number)?.push(other);
                    Self::empty(t)
                }
                _ => Self::empty(t),
            };
            m.merge(body, depth + 1)?;
            Value::Message(m)
        } else {
            scalar(field.kind, body)?
        };
        if field.repeated {
            self.fields.entry(field.number).or_default().push(value);
        } else {
            self.put(field, value);
        }
        Some(true)
    }

    /// Writes the message.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for (&number, values) in &self.fields {
            let Some(field) = self.schema().by_number(number) else {
                continue;
            };
            let wire = field.kind.wire();
            if field.repeated && wire != 2 {
                let mut block = Vec::new();
                for v in values {
                    write_scalar(field.kind, v, &mut block);
                }
                key(number, 2, &mut out);
                write_varint(block.len() as u64, &mut out);
                out.extend(block);
                continue;
            }
            for v in values {
                key(number, wire, &mut out);
                match v {
                    Value::Message(m) => write_block(&m.encode(), &mut out),
                    Value::Text(t) => write_block(t.as_bytes(), &mut out),
                    Value::Bytes(b) => write_block(b, &mut out),
                    v => write_scalar(field.kind, v, &mut out),
                }
            }
        }
        out.extend_from_slice(&self.unknown);
        out
    }

    /// The message in an `Any`, as fields that hold items of several types need it.
    #[must_use]
    pub fn pack(&self) -> Self {
        if self.name() == "google.protobuf.Any" {
            return self.clone();
        }
        let root = if self.name().starts_with("google.") {
            ""
        } else {
            ROOT
        };
        Self::new("google.protobuf.Any")
            .with("type_url", format!("{URL}{root}{}", self.name()))
            .with("value", self.encode())
    }

    /// The message an `Any` holds. `None` when this is no `Any`, its type is not known, or it is an
    /// `Any` itself, which KiCad never sends.
    pub fn unpack(&self) -> Option<Self> {
        if self.name() != "google.protobuf.Any" {
            return None;
        }
        let name = self.text("type_url").rsplit('/').next()?;
        if name == "google.protobuf.Any" {
            return None;
        }
        let body = match self.list("value").last() {
            Some(Value::Bytes(b)) => b.as_slice(),
            _ => &[],
        };
        Self::decode(name, body).ok()
    }

    // ---- JSON ----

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

    fn wrong(&self, reason: impl Into<String>) -> ProtoError {
        ProtoError {
            message: self.name().into(),
            reason: reason.into(),
        }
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

fn enum_text(e: usize, number: i32) -> String {
    let values = &schema().enums[e].values;
    let name = values.iter().find(|(n, _)| *n == number);
    name.map_or_else(|| number.to_string(), |(_, name)| (*name).to_owned())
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

/// The names of all messages, without `kiapi.`.
pub fn names() -> impl Iterator<Item = &'static str> {
    schema().types.iter().filter(|t| !t.map).map(|t| t.name)
}

fn varint(bytes: &mut &[u8]) -> Option<u64> {
    let mut v = 0u64;
    for shift in (0..70).step_by(7) {
        let (&b, rest) = bytes.split_first()?;
        *bytes = rest;
        v |= u64::from(b & 0x7f).checked_shl(shift).unwrap_or(0);
        if b < 0x80 {
            return Some(v);
        }
    }
    None
}

fn take<'a>(bytes: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
    let (head, rest) = bytes.split_at_checked(n)?;
    *bytes = rest;
    Some(head)
}

fn scalar(kind: Kind, mut body: &[u8]) -> Option<Value> {
    Some(match kind {
        Kind::Double => Value::Number(f64::from_le_bytes(body.try_into().ok()?)),
        Kind::Float => Value::Number(f32::from_le_bytes(body.try_into().ok()?).into()),
        Kind::Text => Value::Text(String::from_utf8_lossy(body).into_owned()),
        Kind::Bytes => Value::Bytes(body.to_vec()),
        Kind::Message(_) => return None,
        _ => {
            let v = varint(&mut body)?;
            match kind {
                Kind::Bool => Value::Bool(v != 0),
                Kind::Enum(_) => Value::Enum(v as i32),
                Kind::Uint => Value::Uint(v),
                Kind::Uint32 => Value::Uint((v as u32).into()),
                Kind::Int32 => Value::Int((v as i32).into()),
                Kind::Sint => Value::Int((v >> 1) as i64 ^ -((v & 1) as i64)),
                Kind::Sint32 => {
                    let v = v as u32;
                    Value::Int(((v >> 1) as i32 ^ -((v & 1) as i32)).into())
                }
                _ => Value::Int(v as i64),
            }
        }
    })
}

fn write_scalar(kind: Kind, value: &Value, out: &mut Vec<u8>) {
    match *value {
        Value::Number(v) if kind == Kind::Float => {
            out.extend_from_slice(&(v as f32).to_le_bytes());
        }
        Value::Number(v) => out.extend_from_slice(&v.to_le_bytes()),
        Value::Int(v) if matches!(kind, Kind::Sint | Kind::Sint32) => {
            write_varint(((v << 1) ^ (v >> 63)) as u64, out);
        }
        Value::Int(v) => write_varint(v as u64, out),
        Value::Uint(v) => write_varint(v, out),
        Value::Bool(v) => write_varint(v.into(), out),
        Value::Enum(v) => write_varint(i64::from(v) as u64, out),
        Value::Text(_) | Value::Bytes(_) | Value::Message(_) => {}
    }
}

fn write_varint(mut v: u64, out: &mut Vec<u8>) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn write_block(bytes: &[u8], out: &mut Vec<u8>) {
    write_varint(bytes.len() as u64, out);
    out.extend_from_slice(bytes);
}

fn key(number: u32, wire: u8, out: &mut Vec<u8>) {
    write_varint(u64::from(number) << 3 | u64::from(wire), out);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track() -> Message {
        Message::new("board.types.Track")
            .with("id.value", "a-b")
            .with("start.x_nm", -1_500_000)
            .with("end.y_nm", 3_000_000_000_i64)
            .with("width.value_nm", 250_000)
            .with("layer", "BL_F_Cu")
            .with("locked", "LS_LOCKED")
            .with("net.name", "GND")
    }

    /// The bytes Google's own Python implementation writes for the same track.
    #[test]
    fn writes_what_protocol_buffers_writes() {
        let expected = "0a050a03612d62120b08a0b9a4ffffffffffff01\
                        1a0610 80bcc1960b 2204 0890a10f 2802 3003 3a05 1203474e44";
        let expected = expected.replace(' ', "");
        let bytes: Vec<u8> = (0..expected.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&expected[at..at + 2], 16).unwrap())
            .collect();
        assert_eq!(track().encode(), bytes);
        let back = Message::decode("kiapi.board.types.Track", &track().encode()).unwrap();
        assert_eq!(back, track());
        assert_eq!(back.int("start.x_nm"), -1_500_000);
        assert_eq!(back.enumeration("layer"), "BL_F_Cu");
        assert_eq!(back.kind(), "Track");
    }

    #[test]
    fn json_round_trips() {
        let json = json!({
            "id": {"value": "a-b"}, "start": {"xNm": "-1500000"}, "end": {"yNm": "3000000000"},
            "width": {"valueNm": "250000"}, "locked": "LS_LOCKED", "layer": "BL_F_Cu",
            "net": {"name": "GND"},
        });
        assert_eq!(track().to_json(), json);
        assert_eq!(
            Message::from_json("board.types.Track", &json).unwrap(),
            track()
        );
        // KiCad's own names and plain numbers are read too.
        let json = json!({"start": {"x_nm": 5}, "layer": 3});
        let m = Message::from_json("board.types.Track", &json).unwrap();
        assert_eq!(
            (m.int("start.x_nm"), m.enumeration("layer").as_str()),
            (5, "BL_F_Cu")
        );
    }

    #[test]
    fn json_errors_name_the_field() {
        let e = |json| Message::from_json("board.types.Track", &json).unwrap_err();
        assert!(
            e(json!({"startt": {}}))
                .reason
                .starts_with("has no field startt; it has id")
        );
        assert!(e(json!({"layer": "F.Cu"})).reason.contains("BL_F_Cu"));
        let nested = e(json!({"start": {"xNm": "wide"}}));
        assert_eq!(nested.message, "common.types.Vector2");
        assert_eq!(nested.reason, "xNm cannot be \"wide\"");
        assert!(Message::from_json("board.types.Rail", &json!({})).is_err());
    }

    #[test]
    fn unknown_fields_are_kept() {
        // Field 100, text, and field 3 (a message) sent as a number.
        let mut bytes = track().encode();
        let extra = [0xa2, 0x06, 0x02, b'h', b'i', 0x18, 0x07];
        bytes.extend_from_slice(&extra);
        let mut m = Message::decode("board.types.Track", &bytes).unwrap();
        m.set("width.value_nm", 1);
        assert!(m.encode().ends_with(&extra));
        assert_eq!(m.int("end.y_nm"), 3_000_000_000);
    }

    #[test]
    fn choices_exclude_each_other() {
        let mut m = Message::new("common.types.DocumentSpecifier").with("board_filename", "");
        // An empty member of a choice is still the chosen one.
        assert!(m.has("board_filename"));
        m.set("sheet_path.path_human_readable", "/");
        assert!(!m.has("board_filename") && m.has("sheet_path"));
        m.clear("sheet_path.path_human_readable")
            .set("type", "DOCTYPE_UNKNOWN");
        assert_eq!(m.to_json(), json!({"sheetPath": {}}));
    }

    #[test]
    fn any_and_maps_and_packed_lists() {
        let mut m = Message::new("common.commands.UpdateItems");
        m.push("items", track());
        let json = m.to_json();
        assert_eq!(
            json["items"][0]["@type"],
            "type.googleapis.com/kiapi.board.types.Track"
        );
        assert_eq!(Message::from_json(m.name(), &json).unwrap(), m);
        assert_eq!(m.message("items").unwrap().unpack().unwrap(), track());
        // An item type of a later KiCad survives.
        let later = json!({"items": [{"@type": "x/kiapi.board.types.Later", "value": "AQI="}]});
        assert_eq!(
            Message::from_json(m.name(), &later).unwrap().to_json(),
            later
        );

        let json = json!({"variables": {"REV": "B", "EMPTY": ""}});
        let m = Message::from_json("common.project.TextVariables", &json).unwrap();
        assert_eq!(m.to_json(), json);

        let m = Message::new("common.commands.GetItems")
            .with_all("types", ["KOT_PCB_TRACE", "KOT_PCB_VIA"]);
        assert_eq!(m.encode(), [0x12, 2, 11, 12]);
        assert_eq!(Message::decode(m.name(), &m.encode()).unwrap(), m);
        // One value at a time is read as well.
        assert_eq!(Message::decode(m.name(), &[0x10, 11, 0x10, 12]).unwrap(), m);
    }

    #[test]
    fn merging_changes_only_what_is_named() {
        let mut m = track();
        m.merge_json(&json!({"start": {"yNm": "7"}, "net": null}))
            .unwrap();
        assert_eq!((m.int("start.x_nm"), m.int("start.y_nm")), (-1_500_000, 7));
        assert!(!m.has("net"));
    }

    #[test]
    fn damaged_data_is_an_error() {
        for bytes in [&[0x0a][..], &[0x0a, 5, 1], &[0x0b], &[0xff; 11]] {
            assert!(
                Message::decode("board.types.Track", bytes).is_err(),
                "{bytes:?}"
            );
        }
        // Nested too deep to be KiCad's.
        let mut bytes = Vec::new();
        for _ in 0..200 {
            let mut outer = vec![0x1a];
            write_block(&bytes, &mut outer);
            bytes = outer;
        }
        // TableCell and Zone do not nest; a group of unknown fields does not recurse either.
        assert!(Message::decode("board.types.Group", &bytes).is_ok());
    }

    #[test]
    fn describes_a_message() {
        let d = describe("board.types.Track", 1).unwrap();
        assert_eq!(
            d["messages"]["board.types.Track"]["start"],
            "common.types.Vector2"
        );
        assert_eq!(
            d["messages"]["common.types.Vector2"]["xNm"],
            "integer as text"
        );
        assert!(
            d["enums"]["common.types.LockedState"]
                .to_string()
                .contains("LS_LOCKED")
        );
        assert!(names().count() > 430);
    }
}
