//! The object graph the Core streams to its clients: `DEFTYPE` describes a
//! type (ordered members with a `PropertyType` each), `PUSHOBJ`/`UPDATEOBJ`
//! populate objects with sparse fields, `PUSHSTUB` announces an object id.
//!
//! Ported from `ObjectGraph` in roon-api-reverse-engineering (MIT), which
//! itself mirrors `RemotingClientV2`/`PropertyMapping` from Roon's shipped
//! assemblies. Unknown or truncated data never panics: decoding stops at the
//! first problem and keeps what it has.

use crate::frame::{push, Frame};
use crate::wire::{Reader, WireError};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum PropertyType {
    Int = 0,
    Long,
    Bool,
    Guid,
    Sooid,
    Double,
    Float,
    Char,
    DateTime,
    Enum,
    NullableInt,
    NullableLong,
    NullableBool,
    NullableGuid,
    NullableSooid,
    NullableDouble,
    NullableFloat,
    NullableChar,
    NullableDateTime,
    NullableEnum,
    String,
    ByteArray,
    Message,
    Object,
    LengthPrefixed,
}

impl PropertyType {
    fn from_i32(v: i32) -> Option<Self> {
        use PropertyType::*;
        const ALL: [PropertyType; 25] = [
            Int, Long, Bool, Guid, Sooid, Double, Float, Char, DateTime, Enum, NullableInt,
            NullableLong, NullableBool, NullableGuid, NullableSooid, NullableDouble,
            NullableFloat, NullableChar, NullableDateTime, NullableEnum, String, ByteArray,
            Message, Object, LengthPrefixed,
        ];
        usize::try_from(v).ok().and_then(|i| ALL.get(i).copied())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Int(i64),
    Bool(bool),
    Double(f64),
    Bytes(Vec<u8>),
    Str(String),
    /// A by-ref object (its server-assigned id).
    Ref(u64),
    /// An inline by-value struct.
    Inline { type_name: String, fields: Fields },
    /// An inline struct of a type we were never told about.
    UnknownInline(u32),
}

impl Value {
    pub fn as_ref_id(&self) -> Option<u64> {
        match self {
            Value::Ref(id) => Some(*id),
            _ => None,
        }
    }
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Int(v) => Some(*v),
            _ => None,
        }
    }
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Value::Bytes(b) => Some(b),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }
}

/// Member name → value. Member names are the full .NET property names, e.g.
/// `"System.Sooid Sooloos.Broker.Api.Zone::ZoneId"`; look them up by suffix.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Fields(pub Vec<(String, Value)>);

impl Fields {
    /// The value of the member whose name ends in `::{short}`.
    pub fn get(&self, short: &str) -> Option<&Value> {
        self.0.iter().find_map(|(k, v)| {
            let tail = k.rsplit("::").next()?;
            (tail == short).then_some(v)
        })
    }

    fn set(&mut self, name: &str, value: Value) {
        match self.0.iter_mut().find(|(k, _)| k == name) {
            Some(slot) => slot.1 = value,
            None => self.0.push((name.to_owned(), value)),
        }
    }
}

#[derive(Debug, Clone)]
pub struct TypeDef {
    pub name: String,
    pub members: Vec<(String, Option<PropertyType>)>,
}

#[derive(Debug, Clone, Default)]
pub struct Object {
    pub oid: u64,
    pub type_name: String,
    pub fields: Fields,
    /// Collections (`DataList<T>`, `Query<T>`): the declared count and the
    /// items that came inline.
    pub items: Option<(i32, Vec<Value>)>,
}

impl Object {
    /// True when the type is `…Api.{short}` (either namespace).
    pub fn is(&self, short: &str) -> bool {
        self.type_name.rsplit('.').next() == Some(short)
    }
}

#[derive(Default)]
pub struct Graph {
    types: HashMap<u32, TypeDef>,
    objects: HashMap<u64, Object>,
}

fn short(v: &Value) -> String {
    match v {
        Value::Str(s) => format!("{s:?}"),
        Value::Bytes(b) => b.iter().map(|x| format!("{x:02x}")).collect(),
        Value::Inline { type_name, .. } => format!("<{type_name}>"),
        other => format!("{other:?}"),
    }
}

fn is_query_type(name: &str) -> bool {
    name.contains("Query<") || name.ends_with(".Query")
}

fn data_list_element(name: &str) -> Option<&str> {
    let start = name.find("DataList<")? + "DataList<".len();
    name.strip_suffix('>').map(|s| &s[start..])
}

impl Graph {
    pub fn object(&self, oid: u64) -> Option<&Object> {
        self.objects.get(&oid)
    }

    pub fn objects_of<'a>(&'a self, short: &'a str) -> impl Iterator<Item = &'a Object> + 'a {
        self.objects.values().filter(move |o| o.is(short))
    }

    /// One-line description of an object, for diagnostics.
    pub fn describe(&self, oid: u64) -> String {
        match self.objects.get(&oid) {
            None => format!("#{oid}: not in graph"),
            Some(o) => {
                let fields: Vec<String> = o
                    .fields
                    .0
                    .iter()
                    .map(|(k, v)| format!("{}={}", k.rsplit("::").next().unwrap_or(k), short(v)))
                    .collect();
                let items = o
                    .items
                    .as_ref()
                    .map(|(c, i)| format!(" items={c}/{}", i.len()))
                    .unwrap_or_default();
                format!("#{oid} {}{items} {{{}}}", o.type_name, fields.join(", "))
            }
        }
    }

    /// Describe an object and, recursively, what it references (diagnostics).
    pub fn tree(&self, oid: u64, depth: usize, out: &mut Vec<String>, indent: usize) {
        out.push(format!("{}{}", "  ".repeat(indent), self.describe(oid)));
        if depth == 0 || out.len() > 400 {
            return;
        }
        let Some(o) = self.objects.get(&oid) else { return };
        let mut refs: Vec<u64> = o.fields.0.iter().filter_map(|(_, v)| v.as_ref_id()).collect();
        if let Some((_, items)) = &o.items {
            refs.extend(items.iter().take(12).filter_map(Value::as_ref_id));
        }
        for r in refs {
            self.tree(r, depth - 1, out, indent + 1);
        }
    }

    /// Objects whose type name contains `needle` (diagnostics).
    pub fn find_types(&self, needle: &str) -> Vec<u64> {
        let mut v: Vec<u64> = self
            .objects
            .values()
            .filter(|o| o.type_name.contains(needle))
            .map(|o| o.oid)
            .collect();
        v.sort_unstable();
        v
    }

    pub fn len(&self) -> usize {
        self.objects.len()
    }

    pub fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }

    /// Feed one inbound server request. Returns whether it touched the graph.
    pub fn ingest(&mut self, frame: &Frame) -> bool {
        if frame.is_response {
            return false;
        }
        let mut r = Reader::new(&frame.body);
        let res = match frame.cmd {
            push::DEFTYPE => self.define_type(&mut r),
            push::PUSHOBJ | push::UPDATEOBJ => self.push_obj(&mut r, true),
            push::PUSHSTUB => self.push_obj(&mut r, false),
            _ => return false,
        };
        if let Err(e) = res {
            tracing::debug!("broker: undecodable push (cmd {}): {e}", frame.cmd);
        }
        true
    }

    fn define_type(&mut self, r: &mut Reader) -> Result<(), WireError> {
        let id = r.flex_uint()?;
        let name = r.string()?.unwrap_or_default();
        let count = r.flex_uint()?;
        let mut members = Vec::with_capacity(count.min(1024) as usize);
        for _ in 0..count {
            let m = r.string()?.unwrap_or_default();
            let t = PropertyType::from_i32(r.integer()?);
            members.push((m, t));
        }
        tracing::trace!("broker: type {id} = {name} ({} member(s))", members.len());
        self.types.insert(id, TypeDef { name, members });
        Ok(())
    }

    fn push_obj(&mut self, r: &mut Reader, populate: bool) -> Result<(), WireError> {
        let oid = r.flex_long()?;
        let type_id = r.flex_uint()?;
        let def = self.types.get(&type_id).cloned();
        let type_name = def
            .as_ref()
            .map(|d| d.name.clone())
            .unwrap_or_else(|| format!("#{type_id}"));
        let mut fields = Fields::default();
        let mut items = None;

        if let (true, Some(def)) = (populate, def.as_ref()) {
            if let Some(elem) = data_list_element(&type_name) {
                items = Some(self.read_data_list(r, elem));
            } else if is_query_type(&type_name) {
                items = Some(self.read_query(r));
            } else {
                self.read_sparse(r, def, &mut fields);
            }
        }

        let obj = self.objects.entry(oid).or_insert_with(|| Object {
            oid,
            type_name: type_name.clone(),
            ..Default::default()
        });
        if populate {
            obj.type_name = type_name;
            for (k, v) in fields.0 {
                obj.fields.set(&k, v);
            }
            if items.is_some() {
                obj.items = items;
            }
        }
        Ok(())
    }

    fn read_sparse(&self, r: &mut Reader, def: &TypeDef, out: &mut Fields) {
        loop {
            let Ok(idx) = r.flex_uint() else { return };
            if idx == 0 {
                return;
            }
            let Some((name, Some(t))) = def.members.get(idx as usize - 1) else {
                return; // unknown member or type: can't skip, stop here
            };
            match self.read_value(r, *t) {
                Ok(v) => out.set(name, v),
                Err(_) => return,
            }
        }
    }

    /// `Query<T>`: sparse header with the count at index 1, then the items.
    fn read_query(&self, r: &mut Reader) -> (i32, Vec<Value>) {
        let mut count = 0;
        loop {
            match r.flex_uint() {
                Ok(0) | Err(_) => break,
                Ok(1) => match r.integer() {
                    Ok(c) => count = c,
                    Err(_) => break,
                },
                Ok(_) => break,
            }
        }
        let mut items = Vec::new();
        for _ in 0..count.max(0) {
            if r.remaining() == 0 {
                break;
            }
            match self.read_value(r, PropertyType::Object) {
                Ok(v) => items.push(v),
                Err(_) => break,
            }
        }
        (count, items)
    }

    /// `DataList<T>`: count, then the elements in the element type's codec.
    fn read_data_list(&self, r: &mut Reader, elem: &str) -> (i32, Vec<Value>) {
        let short = elem.rsplit('.').next().unwrap_or(elem);
        let codec = match elem {
            "string" => PropertyType::String,
            "int" => PropertyType::Int,
            "long" => PropertyType::Long,
            "double" => PropertyType::Double,
            "float" => PropertyType::Float,
            "System.DateTime" => PropertyType::DateTime,
            _ if matches!(
                short,
                "DsdStrategy"
                    | "MediaSource"
                    | "TidalStreamFormat"
                    | "QobuzStreamFormat"
                    | "KKBoxStreamFormat"
                    | "NugsStreamFormat"
            ) =>
            {
                PropertyType::Int
            }
            _ => PropertyType::Object,
        };
        let Ok(count) = r.integer() else {
            return (-1, Vec::new());
        };
        let mut items = Vec::new();
        for _ in 0..count.max(0) {
            match self.read_value(r, codec) {
                Ok(v) => items.push(v),
                Err(_) => return (-1, items), // truncated: say so
            }
        }
        (count, items)
    }

    fn read_value(&self, r: &mut Reader, t: PropertyType) -> Result<Value, WireError> {
        use PropertyType as P;
        let opt = |r: &mut Reader, f: &dyn Fn(&mut Reader) -> Result<Value, WireError>| {
            if r.bool()? {
                f(r)
            } else {
                Ok(Value::Null)
            }
        };
        let int = |r: &mut Reader| Ok(Value::Int(r.integer()? as i64));
        let long = |r: &mut Reader| Ok(Value::Int(r.flex_long()? as i64));
        let guid = |r: &mut Reader| Ok(Value::Bytes(r.bytes(16)?.to_vec()));
        let double = |r: &mut Reader| Ok(Value::Double(r.double()?));
        let float = |r: &mut Reader| Ok(Value::Double(r.float()? as f64));
        let bytes = |r: &mut Reader| Ok(r.byte_array()?.map_or(Value::Null, Value::Bytes));
        Ok(match t {
            P::Int | P::Char | P::Enum => int(r)?,
            P::Long | P::DateTime => long(r)?,
            P::Bool => Value::Bool(r.bool()?),
            P::Guid => guid(r)?,
            P::Sooid | P::NullableSooid | P::ByteArray | P::Message => bytes(r)?,
            P::Double => double(r)?,
            P::Float => float(r)?,
            P::NullableInt | P::NullableChar | P::NullableEnum => opt(r, &int)?,
            P::NullableLong | P::NullableDateTime => opt(r, &long)?,
            P::NullableGuid => opt(r, &guid)?,
            P::NullableDouble => opt(r, &double)?,
            P::NullableFloat => opt(r, &float)?,
            P::NullableBool => match r.u8()? {
                0 => Value::Bool(false),
                1 => Value::Bool(true),
                _ => Value::Null,
            },
            P::String => r.string()?.map_or(Value::Null, Value::Str),
            P::LengthPrefixed => {
                let len = r.integer()?;
                let len = usize::try_from(len).map_err(|_| WireError::BadLength(len))?;
                Value::Bytes(r.bytes(len)?.to_vec())
            }
            P::Object => match r.flex_long()? {
                0 => Value::Null,
                1 => {
                    let tid = r.flex_uint()?;
                    let len = r.integer()?;
                    let len = usize::try_from(len).map_err(|_| WireError::BadLength(len))?;
                    let mut sub = Reader::new(r.bytes(len)?);
                    match self.types.get(&tid) {
                        Some(def) => {
                            let mut fields = Fields::default();
                            self.read_sparse(&mut sub, def, &mut fields);
                            Value::Inline {
                                type_name: def.name.clone(),
                                fields,
                            }
                        }
                        None => Value::UnknownInline(tid),
                    }
                }
                oid => Value::Ref(oid),
            },
        })
    }

    /// Decode a method return value serialized with the `Object` encoding.
    pub fn decode_return(&self, payload: &[u8]) -> Result<Value, WireError> {
        self.read_value(&mut Reader::new(payload), PropertyType::Object)
    }

    /// Decode an `IList<T>` / `IEnumerable<T>` return value of by-ref or
    /// struct elements: `flexInt(bodyLen) + flexInt(count) + Object*` — the
    /// same framing as collection arguments. Seen live for
    /// `Queue::GetItems` on Roon 2.75 (an empty queue is `01 00`).
    pub fn decode_list_return(&self, payload: &[u8]) -> Result<Vec<Value>, WireError> {
        let mut r = Reader::new(payload);
        let len = r.integer()?;
        let len = usize::try_from(len).map_err(|_| WireError::BadLength(len))?;
        let mut body = Reader::new(r.bytes(len)?);
        let count = body.integer()?;
        let count = usize::try_from(count).map_err(|_| WireError::BadLength(count))?;
        let mut out = Vec::with_capacity(count.min(100_000));
        for _ in 0..count {
            out.push(self.read_value(&mut body, PropertyType::Object)?);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::Writer;

    fn frame(cmd: u8, body: Vec<u8>) -> Frame {
        Frame {
            is_response: false,
            cmd,
            rid: None,
            is_final: false,
            body,
        }
    }

    fn deftype(id: i32, name: &str, members: &[(&str, i32)]) -> Frame {
        let mut w = Writer::new();
        w.flex_int(id).string(name).flex_int(members.len() as i32);
        for (m, t) in members {
            w.string(m).flex_int(*t);
        }
        frame(push::DEFTYPE, w.into_bytes())
    }

    #[test]
    fn zone_queue_and_transport_items() {
        let mut g = Graph::default();
        g.ingest(&deftype(
            1,
            "Sooloos.Broker.Api.Zone",
            &[
                ("System.Sooid Sooloos.Broker.Api.Zone::ZoneId", 4),
                ("Sooloos.Broker.Api.Queue Sooloos.Broker.Api.Zone::Queue", 23),
                ("string Sooloos.Broker.Api.Zone::Name", 20),
            ],
        ));
        g.ingest(&deftype(
            2,
            "Sooloos.Broker.Api.TransportItem",
            &[
                ("long Sooloos.Broker.Api.TransportItem::TransportItemId", 1),
                ("bool Sooloos.Broker.Api.TransportItem::IsCurrent", 2),
            ],
        ));
        g.ingest(&deftype(
            3,
            "Sooloos.Broker.Api.DataList<Sooloos.Broker.Api.TransportItem>",
            &[],
        ));

        // Zone 40: ZoneId = [1,2,3], Queue → 41, Name = "Den"
        let mut w = Writer::new();
        w.flex_long(40).flex_int(1);
        w.flex_int(1).flex_int(3).raw(&[1, 2, 3]);
        w.flex_int(2).flex_long(41);
        w.flex_int(3).string("Den");
        w.flex_int(0);
        g.ingest(&frame(push::PUSHOBJ, w.into_bytes()));

        for (oid, id, cur) in [(50u64, 1001u64, true), (51, 1002, false)] {
            let mut w = Writer::new();
            w.flex_long(oid).flex_int(2);
            w.flex_int(1).flex_long(id).flex_int(2).raw(&[cur as u8]).flex_int(0);
            g.ingest(&frame(push::PUSHOBJ, w.into_bytes()));
        }
        let mut w = Writer::new();
        w.flex_long(60).flex_int(3).flex_int(2).flex_long(50).flex_long(51);
        g.ingest(&frame(push::PUSHOBJ, w.into_bytes()));

        let zone = g.objects_of("Zone").next().unwrap();
        assert_eq!(zone.fields.get("ZoneId").unwrap().as_bytes(), Some(&[1u8, 2, 3][..]));
        assert_eq!(zone.fields.get("Queue").unwrap().as_ref_id(), Some(41));
        assert_eq!(zone.fields.get("Name").unwrap().as_str(), Some("Den"));

        let list = g.object(60).unwrap();
        let (count, items) = list.items.as_ref().unwrap();
        assert_eq!(*count, 2);
        assert_eq!(items, &vec![Value::Ref(50), Value::Ref(51)]);
        let item = g.object(51).unwrap();
        assert_eq!(item.fields.get("TransportItemId").unwrap().as_i64(), Some(1002));
        assert_eq!(item.fields.get("IsCurrent").unwrap().as_bool(), Some(false));

        // PUSHSTUB must not erase a populated object; UPDATEOBJ merges.
        let mut w = Writer::new();
        w.flex_long(51).flex_int(2);
        g.ingest(&frame(push::PUSHSTUB, w.into_bytes()));
        let mut w = Writer::new();
        w.flex_long(51).flex_int(2).flex_int(2).raw(&[1]).flex_int(0);
        g.ingest(&frame(push::UPDATEOBJ, w.into_bytes()));
        let item = g.object(51).unwrap();
        assert_eq!(item.fields.get("TransportItemId").unwrap().as_i64(), Some(1002));
        assert_eq!(item.fields.get("IsCurrent").unwrap().as_bool(), Some(true));

        assert_eq!(g.decode_return(&[60]).unwrap(), Value::Ref(60));
    }

    #[test]
    fn list_return_as_seen_live() {
        let g = Graph::default();
        assert_eq!(g.decode_list_return(&[0x01, 0x00]).unwrap(), vec![]);
        // len 7, count 2, refs 42216 and 39636 (bytes from a Roon 2.75 reply)
        let p = [0x07, 0x02, 0x82, 0xc9, 0x68, 0x82, 0xb5, 0x54];
        assert_eq!(
            g.decode_list_return(&p).unwrap(),
            vec![Value::Ref(42216), Value::Ref(39636)]
        );
        assert!(g.decode_list_return(&[0x07, 0x02, 0x82]).is_err());
    }

    #[test]
    fn garbage_does_not_panic() {
        let mut g = Graph::default();
        g.ingest(&deftype(1, "X.Zone", &[("a::B", 99)]));
        for body in [vec![], vec![0xff; 40], vec![1, 1, 1, 0x80], vec![7, 1, 1]] {
            for cmd in [3, 4, 5, 7] {
                g.ingest(&frame(cmd, body.clone()));
            }
        }
        let _ = g.decode_return(&[1, 9, 0x7f]);
    }
}
