//! [`Data`]: the plain values that cross between a service and the
//! language.
//!
//! `strand-services` never sees the VM's `Value` (architecture.md,
//! "Several service crates, one host"): service state is typed Rust, and
//! where something must be handled by name (the language side converting
//! a field to a `Value`, a write or an action's arguments coming back) it
//! goes through `Data`, a small dynamic mirror of the schema's types:
//! records by type and field name, enums by variant name.
//!
//! [`ToData`], [`FromData`] and [`SchemaType`] are implemented for the
//! primitives here and derived for records and enums
//! (`#[derive(Data)]`).

use std::borrow::Cow;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

/// A name in [`Data`]: static for what services produce, owned for what
/// comes back from the language.
pub type Name = Cow<'static, str>;

/// A colour as the schema's `color`: straight sRGB channels, 0 to 1.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Rgba {
    /// An opaque colour.
    pub fn rgb(r: f32, g: f32, b: f32) -> Rgba {
        Rgba { r, g, b, a: 1.0 }
    }
}

/// A value of a schema type, by name.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Data {
    /// `null`, and an absent optional.
    #[default]
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(Arc<str>),
    Duration(Duration),
    /// (player-raise-seek) A `duration` below zero, by its size: `-15s`
    /// as the language computes it, so an action that moves by a time
    /// (`media.seek(by: -15s)`) hears the sign. [`Duration`]'s `FromData`
    /// reads it as zero, as a timeout or a span cannot be negative.
    NegDuration(Duration),
    Color(Rgba),
    List(Vec<Data>),
    /// A record value: its schema type and its fields by name.
    Record {
        ty: Name,
        fields: Vec<(Name, Data)>,
    },
    /// An enum variant by name.
    Enum {
        ty: Name,
        variant: Name,
    },
}

static NULL: Data = Data::Null;

impl Data {
    /// (report) Writes the value as compact JSON, as a glitch report's
    /// ring and snapshot hold values (docs/architecture.md, "Glitch
    /// reports", Values): records as objects of their fields, lists as
    /// arrays, enums by variant name, durations in ms, colours as
    /// `"#rrggbbaa"`, a non-finite number as `null`. `keep` decides for
    /// each text whether it is written; one it refuses is written
    /// `{"~text": N}`, N its length in characters.
    pub fn write_json(
        &self,
        w: &mut dyn fmt::Write,
        keep: &mut dyn FnMut(&str) -> bool,
    ) -> fmt::Result {
        use strand_core::flight::{json_color, json_held, json_number, json_text};
        match self {
            Data::Null => w.write_str("null"),
            Data::Bool(b) => w.write_str(if *b { "true" } else { "false" }),
            Data::Int(i) => write!(w, "{i}"),
            Data::Float(f) => json_number(w, *f),
            Data::Text(t) => {
                if keep(t) {
                    json_text(w, t)
                } else {
                    json_held(w, t)
                }
            }
            Data::Duration(d) => json_number(w, d.as_secs_f64() * 1000.0),
            Data::NegDuration(d) => json_number(w, -d.as_secs_f64() * 1000.0),
            Data::Color(c) => json_color(w, [c.r, c.g, c.b, c.a]),
            Data::List(items) => {
                w.write_char('[')?;
                for (i, d) in items.iter().enumerate() {
                    if i > 0 {
                        w.write_char(',')?;
                    }
                    d.write_json(w, keep)?;
                }
                w.write_char(']')
            }
            // (doc-formats) An XML element's repeated names, kept in
            // place in the record, are one array at the first one's
            // place: JSON's objects have each key once.
            Data::Record { ty, fields } if ty == crate::custom::ELEMENT => {
                let mut groups: Vec<(&str, Vec<&Data>)> = Vec::new();
                let mut at: std::collections::HashMap<&str, usize> = Default::default();
                for (name, d) in fields {
                    match at.get(&**name) {
                        Some(&i) => groups[i].1.push(d),
                        None => {
                            at.insert(name, groups.len());
                            groups.push((name, vec![d]));
                        }
                    }
                }
                w.write_char('{')?;
                for (i, (name, ds)) in groups.iter().enumerate() {
                    if i > 0 {
                        w.write_char(',')?;
                    }
                    json_text(w, name)?;
                    w.write_char(':')?;
                    match ds.as_slice() {
                        [d] => d.write_json(w, keep)?,
                        ds => {
                            w.write_char('[')?;
                            for (j, d) in ds.iter().enumerate() {
                                if j > 0 {
                                    w.write_char(',')?;
                                }
                                d.write_json(w, keep)?;
                            }
                            w.write_char(']')?;
                        }
                    }
                }
                w.write_char('}')
            }
            Data::Record { fields, .. } => {
                w.write_char('{')?;
                for (i, (name, d)) in fields.iter().enumerate() {
                    if i > 0 {
                        w.write_char(',')?;
                    }
                    json_text(w, name)?;
                    w.write_char(':')?;
                    d.write_json(w, keep)?;
                }
                w.write_char('}')
            }
            Data::Enum { variant, .. } => json_text(w, variant),
        }
    }

    /// A short name of the kind of value, for errors.
    pub fn kind(&self) -> &'static str {
        match self {
            Data::Null => "null",
            Data::Bool(_) => "bool",
            Data::Int(_) => "int",
            Data::Float(_) => "float",
            Data::Text(_) => "text",
            Data::Duration(_) | Data::NegDuration(_) => "duration",
            Data::Color(_) => "color",
            Data::List(_) => "list",
            Data::Record { .. } => "record",
            Data::Enum { .. } => "enum",
        }
    }

    /// A text value.
    pub fn text(s: impl Into<Arc<str>>) -> Data {
        Data::Text(s.into())
    }

    /// The field `name` of a record (`None` for anything else, or a
    /// record without it).
    pub fn field(&self, name: &str) -> Option<&Data> {
        match self {
            Data::Record { fields, .. } => fields.iter().find(|(n, _)| n == name).map(|(_, d)| d),
            _ => None,
        }
    }

    /// `self` with the value at `path` replaced by `value`: what a write
    /// into a field below a service field does (`audio.sink.volume`).
    pub fn with_path(&self, path: &[Step], value: Data) -> Result<Data, DataError> {
        let Some((first, rest)) = path.split_first() else {
            return Ok(value);
        };
        match (first, self) {
            (Step::Field(name), Data::Record { ty, fields }) => {
                let mut fields = fields.clone();
                let Some(slot) = fields.iter_mut().find(|(n, _)| n == name) else {
                    return Err(DataError::new(format!("{ty} has no field `{name}`")));
                };
                slot.1 = slot.1.with_path(rest, value)?;
                Ok(Data::Record {
                    ty: ty.clone(),
                    fields,
                })
            }
            (Step::Index(i), Data::List(items)) => {
                let mut items = items.clone();
                let Some(slot) = items.get_mut(*i) else {
                    return Err(DataError::new(format!(
                        "index {i} out of range for {}",
                        items.len()
                    )));
                };
                *slot = slot.with_path(rest, value)?;
                Ok(Data::List(items))
            }
            (step, other) => Err(DataError::new(format!(
                "cannot write `{step}` inside a {}",
                other.kind()
            ))),
        }
    }
}

/// One step of a path below a service field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Field(String),
    Index(usize),
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Step::Field(n) => write!(f, ".{n}"),
            Step::Index(i) => write!(f, "[{i}]"),
        }
    }
}

/// A value that did not fit the type asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataError(pub String);

impl DataError {
    pub fn new(msg: impl Into<String>) -> DataError {
        DataError(msg.into())
    }

    /// "expected `ty`, got a `kind`".
    pub fn expected(ty: &str, got: &Data) -> DataError {
        DataError(format!("expected {ty}, got {}", got.kind()))
    }

    /// The error inside field or argument `name`.
    pub fn within(self, name: &str) -> DataError {
        DataError(format!("{name}: {}", self.0))
    }
}

impl fmt::Display for DataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DataError {}

/// The field `name` of a record of type `ty` ([`Data::Null`] when the
/// record lacks it, so an optional field may be left out).
pub fn record_field<'a>(d: &'a Data, ty: &str, name: &str) -> Result<&'a Data, DataError> {
    match d {
        Data::Record { fields, .. } => Ok(fields
            .iter()
            .find(|(n, _)| n == name)
            .map_or(&NULL, |(_, v)| v)),
        other => Err(DataError::expected(ty, other)),
    }
}

/// Into [`Data`].
pub trait ToData {
    fn to_data(&self) -> Data;
}

/// Out of [`Data`].
pub trait FromData: Sized {
    fn from_data(d: &Data) -> Result<Self, DataError>;
}

/// The type as the schema language writes it (`float`, `[Workspace]`,
/// `text?`): what a store's fields are checked against.
pub trait SchemaType {
    fn schema_type() -> String;
}

macro_rules! prim {
    ($t:ty, $schema:literal, $to:expr, $from:expr) => {
        impl ToData for $t {
            fn to_data(&self) -> Data {
                #[allow(clippy::redundant_closure_call)]
                ($to)(self)
            }
        }
        impl FromData for $t {
            fn from_data(d: &Data) -> Result<Self, DataError> {
                #[allow(clippy::redundant_closure_call)]
                ($from)(d).ok_or_else(|| DataError::expected($schema, d))
            }
        }
        impl SchemaType for $t {
            fn schema_type() -> String {
                $schema.to_string()
            }
        }
    };
}

prim!(
    bool,
    "bool",
    |b: &bool| Data::Bool(*b),
    |d: &Data| match d {
        Data::Bool(b) => Some(*b),
        _ => None,
    }
);
prim!(i64, "int", |n: &i64| Data::Int(*n), |d: &Data| match d {
    Data::Int(n) => Some(*n),
    _ => None,
});
prim!(
    i32,
    "int",
    |n: &i32| Data::Int(i64::from(*n)),
    |d: &Data| {
        match d {
            Data::Int(n) => i32::try_from(*n).ok(),
            _ => None,
        }
    }
);
prim!(
    u32,
    "int",
    |n: &u32| Data::Int(i64::from(*n)),
    |d: &Data| {
        match d {
            Data::Int(n) => u32::try_from(*n).ok(),
            _ => None,
        }
    }
);
prim!(
    u64,
    "int",
    |n: &u64| Data::Int(i64::try_from(*n).unwrap_or(i64::MAX)),
    |d: &Data| match d {
        Data::Int(n) => u64::try_from(*n).ok(),
        _ => None,
    }
);
prim!(
    f64,
    "float",
    |n: &f64| Data::Float(*n),
    |d: &Data| match d {
        Data::Float(n) => Some(*n),
        Data::Int(n) => Some(*n as f64),
        _ => None,
    }
);
prim!(
    f32,
    "float",
    |n: &f32| Data::Float(f64::from(*n)),
    |d: &Data| match d {
        Data::Float(n) => Some(*n as f32),
        Data::Int(n) => Some(*n as f32),
        _ => None,
    }
);
/// A secret answer (`auth.submit`, `polkit.respond`, `greetd.submit`, a
/// Bluetooth request's `respond`): its text copied once, into a buffer
/// wiped when dropped, so an action dropped anywhere on its way (a stopped
/// or backing-off store, an answer to nothing) leaves no copy of the
/// service's own in freed memory. The text it was copied from is the
/// VM's, ordinary text until the config clears the field.
impl FromData for strand_auth::Password {
    fn from_data(d: &Data) -> Result<Self, DataError> {
        match d {
            Data::Text(s) => {
                let mut bytes = Vec::with_capacity(s.len());
                bytes.extend_from_slice(s.as_bytes());
                Ok(strand_auth::Password::from_bytes(bytes))
            }
            _ => Err(DataError::expected("text", d)),
        }
    }
}

prim!(
    String,
    "text",
    |s: &String| Data::Text(s.as_str().into()),
    |d: &Data| match d {
        Data::Text(s) => Some(s.to_string()),
        _ => None,
    }
);
prim!(
    Arc<str>,
    "text",
    |s: &Arc<str>| Data::Text(s.clone()),
    |d: &Data| match d {
        Data::Text(s) => Some(s.clone()),
        _ => None,
    }
);
prim!(
    Duration,
    "duration",
    |t: &Duration| Data::Duration(*t),
    |d: &Data| match d {
        Data::Duration(t) => Some(*t),
        // Below zero: none at all, as before the sign crossed.
        Data::NegDuration(_) => Some(Duration::ZERO),
        _ => None,
    }
);

/// (player-raise-seek) A `duration` that may be below zero, in seconds:
/// what an action that moves by a time takes (`media.seek(by: -15s)`
/// seeks back). Read from [`Data::Duration`] and [`Data::NegDuration`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Offset(pub f64);

impl ToData for Offset {
    fn to_data(&self) -> Data {
        let size = Duration::try_from_secs_f64(self.0.abs()).unwrap_or(Duration::MAX);
        if self.0 < 0.0 {
            Data::NegDuration(size)
        } else {
            Data::Duration(size)
        }
    }
}

impl FromData for Offset {
    fn from_data(d: &Data) -> Result<Self, DataError> {
        match d {
            Data::Duration(t) => Ok(Offset(t.as_secs_f64())),
            Data::NegDuration(t) => Ok(Offset(-t.as_secs_f64())),
            _ => Err(DataError::expected("duration", d)),
        }
    }
}

impl SchemaType for Offset {
    fn schema_type() -> String {
        "duration".to_string()
    }
}
prim!(
    Rgba,
    "color",
    |c: &Rgba| Data::Color(*c),
    |d: &Data| match d {
        Data::Color(c) => Some(*c),
        _ => None,
    }
);

impl ToData for () {
    fn to_data(&self) -> Data {
        Data::Null
    }
}

impl<T: ToData> ToData for Option<T> {
    fn to_data(&self) -> Data {
        self.as_ref().map_or(Data::Null, ToData::to_data)
    }
}

impl<T: FromData> FromData for Option<T> {
    fn from_data(d: &Data) -> Result<Self, DataError> {
        match d {
            Data::Null => Ok(None),
            d => T::from_data(d).map(Some),
        }
    }
}

impl<T: SchemaType> SchemaType for Option<T> {
    fn schema_type() -> String {
        format!("{}?", T::schema_type())
    }
}

impl<T: ToData> ToData for Vec<T> {
    fn to_data(&self) -> Data {
        Data::List(self.iter().map(ToData::to_data).collect())
    }
}

impl<T: FromData> FromData for Vec<T> {
    fn from_data(d: &Data) -> Result<Self, DataError> {
        match d {
            Data::List(items) => items.iter().map(T::from_data).collect(),
            Data::Null => Ok(Vec::new()),
            other => Err(DataError::expected("list", other)),
        }
    }
}

impl<T: SchemaType> SchemaType for Vec<T> {
    fn schema_type() -> String {
        format!("[{}]", T::schema_type())
    }
}

impl ToData for Data {
    fn to_data(&self) -> Data {
        self.clone()
    }
}

impl FromData for Data {
    fn from_data(d: &Data) -> Result<Self, DataError> {
        Ok(d.clone())
    }
}

/// Any value, untyped: what a no-code service reads before the language
/// side converts it to the field's declared type ([`crate::custom`]).
impl SchemaType for Data {
    fn schema_type() -> String {
        "any".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (report) A value as compact JSON, each text kept or held back as
    /// `keep` decides.
    #[test]
    fn write_json_types_values_and_holds_back_texts() {
        let d = Data::List(vec![
            Data::Record {
                ty: "Sink".into(),
                fields: vec![
                    ("name".into(), Data::text("Speakers")),
                    ("volume".into(), Data::Float(0.5)),
                    ("muted".into(), Data::Bool(false)),
                    ("port".into(), Data::Null),
                ],
            },
            Data::Enum {
                ty: "Urgency".into(),
                variant: "critical".into(),
            },
            Data::Duration(Duration::from_millis(1500)),
            Data::NegDuration(Duration::from_millis(250)),
            Data::Color(Rgba::rgb(1.0, 0.0, 0.0)),
            Data::Int(-3),
            Data::text("secret \"x\""),
        ]);
        let mut s = String::new();
        d.write_json(&mut s, &mut |t| t != "secret \"x\"").unwrap();
        assert_eq!(
            s,
            r##"[{"name":"Speakers","volume":0.5,"muted":false,"port":null},"critical",1500,-250,"#ff0000ff",-3,{"~text":10}]"##
        );
        let v: serde_json::Value = serde_json::from_str(&s).unwrap();
        assert_eq!(v[0]["name"], "Speakers");
    }

    /// (doc-formats) An XML element's record keeps repeated names in
    /// place; as JSON they are one array where the first one stood, so a
    /// report or replay holds valid JSON with every value.
    #[test]
    fn element_records_write_grouped_json() {
        let d = crate::custom::Document::parse(
            "<item a=\"1\"><category>x</category><title>t</title><category>y</category>tail</item>",
        )
        .into_data();
        let mut s = String::new();
        d.write_json(&mut s, &mut |_| true).unwrap();
        assert_eq!(
            s,
            r##"{"@a":"1","category":["x","y"],"title":"t","#text":"tail"}"##
        );
        let v: serde_json::Value = serde_json::from_str(&s).unwrap();
        assert_eq!(v["category"][1], "y");
    }

    #[test]
    fn primitives_round_trip() {
        assert_eq!(f64::from_data(&0.5f64.to_data()), Ok(0.5));
        assert_eq!(f64::from_data(&Data::Int(2)), Ok(2.0));
        assert_eq!(Option::<f64>::from_data(&Data::Null), Ok(None));
        assert_eq!(
            Vec::<f64>::from_data(&vec![0.1f64, 0.2].to_data()),
            Ok(vec![0.1, 0.2])
        );
        assert!(bool::from_data(&Data::Int(1)).is_err());
        assert_eq!(<Vec<Option<f64>>>::schema_type(), "[float?]");
        assert_eq!(<Option<Duration>>::schema_type(), "duration?");
    }

    /// (player-raise-seek) A duration below zero keeps its sign as an
    /// [`Offset`], and reads as zero where a plain [`Duration`] is taken.
    #[test]
    fn a_negative_duration_keeps_its_sign_as_an_offset() {
        let back = Data::NegDuration(Duration::from_millis(15_000));
        assert_eq!(Offset::from_data(&back), Ok(Offset(-15.0)));
        assert_eq!(Offset(-15.0).to_data(), back);
        assert_eq!(
            Offset::from_data(&Data::Duration(Duration::from_secs(5))),
            Ok(Offset(5.0))
        );
        assert_eq!(
            Offset(5.0).to_data(),
            Data::Duration(Duration::from_secs(5))
        );
        assert!(Offset::from_data(&Data::Float(-15.0)).is_err());
        assert_eq!(Duration::from_data(&back), Ok(Duration::ZERO));
        assert_eq!(back.kind(), "duration");
        assert_eq!(Offset::schema_type(), "duration");
    }

    #[test]
    fn paths_replace_one_leaf() {
        let sink = Data::Record {
            ty: "AudioDevice".into(),
            fields: vec![
                ("volume".into(), Data::Float(0.4)),
                ("muted".into(), Data::Bool(false)),
            ],
        };
        let new = sink
            .with_path(&[Step::Field("volume".into())], Data::Float(0.8))
            .unwrap();
        assert_eq!(new.field("volume"), Some(&Data::Float(0.8)));
        assert_eq!(new.field("muted"), Some(&Data::Bool(false)));
        assert!(
            sink.with_path(&[Step::Field("nope".into())], Data::Null)
                .is_err()
        );
        assert!(sink.with_path(&[Step::Index(0)], Data::Null).is_err());
    }
}
