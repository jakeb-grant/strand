//! A node's `Props` param (what the audio thread reads: channel volumes,
//! mute), a device's `Route` param (where a card's volume is written) and
//! (audio-routing) its `EnumProfile` and `Profile` params (a card's
//! profiles, and the one it uses).
//! Pure functions over pod bytes, so they are tested without a PipeWire
//! daemon.

use pipewire::spa::pod::serialize::PodSerializer;
use pipewire::spa::pod::{Object, Property, PropertyFlags, Value, ValueArray};
use pipewire::spa::sys;

/// (review) The values the params here are read for. libspa's own reader
/// takes a pod whole, whatever is in it, and panics on some (a choice of
/// values 0 bytes long, a pointer of an odd size) or recurses as deep as it
/// nests: in a callback C calls, either ends the shell, and any program
/// that makes a node writes what is in its params. This one looks only at
/// an object's own properties, one level deep.
#[derive(Debug, PartialEq)]
enum Read {
    Bool(bool),
    Id(u32),
    Int(i32),
    Float(f32),
    Floats(Vec<f32>),
    Text(String),
}

/// The word at byte `at`.
fn word(b: &[u8], at: usize) -> Option<u32> {
    let w = b.get(at..at.checked_add(4)?)?;
    w.try_into().ok().map(u32::from_ne_bytes)
}

/// The pod at the front of `b`: its type, its body, and what follows it
/// (each starts on 8 bytes; the last may lack its padding).
fn pod(b: &[u8]) -> Option<(u32, &[u8], &[u8])> {
    let end = 8usize.checked_add(word(b, 0)? as usize)?;
    let body = b.get(8..end)?;
    let next = end.checked_next_multiple_of(8)?.min(b.len());
    Some((word(b, 4)?, body, &b[next..]))
}

/// The properties of the object of type `ty` that `bytes` is: their keys
/// and values, those of a type [`Read`] lacks left out. `None` for
/// anything else.
fn properties(bytes: &[u8], ty: u32) -> Option<Vec<(u32, Read)>> {
    let (kind, body, _) = pod(bytes)?;
    if kind != sys::SPA_TYPE_Object || word(body, 0)? != ty {
        return None;
    }
    // After the object's type and id: a key, flags and a pod each.
    let mut rest = body.get(8..)?;
    let mut out = Vec::new();
    while !rest.is_empty() {
        let key = word(rest, 0)?;
        let (kind, value, next) = pod(rest.get(8..)?)?;
        if let Some(v) = read(kind, value) {
            out.push((key, v));
        }
        rest = next;
    }
    Some(out)
}

fn read(kind: u32, b: &[u8]) -> Option<Read> {
    Some(match kind {
        sys::SPA_TYPE_Bool => Read::Bool(word(b, 0)? != 0),
        sys::SPA_TYPE_Id => Read::Id(word(b, 0)?),
        sys::SPA_TYPE_Int => Read::Int(word(b, 0)? as i32),
        sys::SPA_TYPE_Float => Read::Float(f32::from_bits(word(b, 0)?)),
        sys::SPA_TYPE_String => {
            let text = b.split(|c| *c == 0).next()?;
            Read::Text(std::str::from_utf8(text).ok()?.to_owned())
        }
        // The size and type of its values, then the values.
        sys::SPA_TYPE_Array if word(b, 0)? == 4 && word(b, 4)? == sys::SPA_TYPE_Float => {
            let values = b.get(8..)?.chunks_exact(4);
            Read::Floats(
                values
                    .filter_map(|v| word(v, 0))
                    .map(f32::from_bits)
                    .collect(),
            )
        }
        _ => return None,
    })
}

/// What a `Props` param says about volume and mute. Fields the param does
/// not carry are `None` (a `Props` event may carry only some of them).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Props {
    /// `channelVolumes`: linear, one per channel.
    pub channel_volumes: Option<Vec<f32>>,
    /// `volume`: one linear master volume (used only when a node has no
    /// channel volumes).
    pub volume: Option<f32>,
    /// `mute`.
    pub mute: Option<bool>,
}

impl Props {
    /// Reads a `Props` object pod. `None` for anything else (another
    /// param, or bytes that are not a pod object).
    pub fn parse(bytes: &[u8]) -> Option<Props> {
        let properties = properties(bytes, sys::SPA_TYPE_OBJECT_Props)?;
        let mut out = Props::default();
        for p in properties {
            match p {
                (sys::SPA_PROP_channelVolumes, Read::Floats(v)) => {
                    out.channel_volumes = Some(v);
                }
                (sys::SPA_PROP_volume, Read::Float(v)) => out.volume = Some(v),
                (sys::SPA_PROP_mute, Read::Bool(m)) => out.mute = Some(m),
                _ => {}
            }
        }
        Some(out)
    }

    /// The `Props` object pod setting what is `Some` here.
    pub fn to_pod(&self) -> Result<Vec<u8>, String> {
        serialize(&self.to_value())
    }

    /// The `Props` object setting what is `Some` here.
    fn to_value(&self) -> Value {
        let mut properties = Vec::new();
        if let Some(v) = &self.channel_volumes {
            properties.push(Property {
                key: sys::SPA_PROP_channelVolumes,
                flags: PropertyFlags::empty(),
                value: Value::ValueArray(ValueArray::Float(v.clone())),
            });
        }
        if let Some(v) = self.volume {
            properties.push(Property {
                key: sys::SPA_PROP_volume,
                flags: PropertyFlags::empty(),
                value: Value::Float(v),
            });
        }
        if let Some(m) = self.mute {
            properties.push(Property {
                key: sys::SPA_PROP_mute,
                flags: PropertyFlags::empty(),
                value: Value::Bool(m),
            });
        }
        Value::Object(Object {
            type_: sys::SPA_TYPE_OBJECT_Props,
            id: sys::SPA_PARAM_Props,
            properties,
        })
    }
}

fn serialize(value: &Value) -> Result<Vec<u8>, String> {
    PodSerializer::serialize(std::io::Cursor::new(Vec::new()), value)
        .map(|(cursor, _)| cursor.into_inner())
        .map_err(|e| format!("cannot build a pod: {e:?}"))
}

/// One of a device's active routes (its `Route` param): the port a card
/// profile device (`card.profile.device` of a node) plays to or records
/// from now, as ALSA cards (ACP) and Bluetooth devices report them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Route {
    /// The route's index (`SPA_PARAM_ROUTE_index`).
    pub index: i32,
    /// The card profile device it belongs to (`SPA_PARAM_ROUTE_device`),
    /// what a node's `card.profile.device` names.
    pub device: i32,
}

impl Route {
    /// Reads a `Route` object pod. `None` for anything else, or a route
    /// without an index or device.
    pub fn parse(bytes: &[u8]) -> Option<Route> {
        let properties = properties(bytes, sys::SPA_TYPE_OBJECT_ParamRoute)?;
        let (mut index, mut device) = (None, None);
        for p in properties {
            match p {
                (sys::SPA_PARAM_ROUTE_index, Read::Int(i)) => index = Some(i),
                (sys::SPA_PARAM_ROUTE_device, Read::Int(d)) => device = Some(d),
                _ => {}
            }
        }
        Some(Route {
            index: index?,
            device: device?,
        })
    }

    /// The `Route` pod that sets `props` on this route and asks the
    /// session manager to save them (`save: true`), as `wpctl
    /// set-volume` and pipewire-pulse write a card's volume and mute.
    pub fn write_pod(&self, props: &Props) -> Result<Vec<u8>, String> {
        serialize(&Value::Object(Object {
            type_: sys::SPA_TYPE_OBJECT_ParamRoute,
            id: sys::SPA_PARAM_Route,
            properties: vec![
                Property::new(sys::SPA_PARAM_ROUTE_index, Value::Int(self.index)),
                Property::new(sys::SPA_PARAM_ROUTE_device, Value::Int(self.device)),
                Property::new(sys::SPA_PARAM_ROUTE_props, props.to_value()),
                Property::new(sys::SPA_PARAM_ROUTE_save, Value::Bool(true)),
            ],
        }))
    }
}

/// (audio-routing) Whether a card says a profile can be used now
/// (`enum spa_param_availability`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Availability {
    /// The card does not say.
    #[default]
    Unknown,
    /// Not available (what it needs is unplugged).
    No,
    /// Available.
    Yes,
}

impl Availability {
    fn of(id: u32) -> Availability {
        match id {
            sys::SPA_PARAM_AVAILABILITY_no => Availability::No,
            sys::SPA_PARAM_AVAILABILITY_yes => Availability::Yes,
            _ => Availability::Unknown,
        }
    }
}

/// (audio-routing) One of a card's profiles: an item of its
/// `EnumProfile` param, or (only `index` read) its active `Profile`, as
/// ALSA cards (ACP) and Bluetooth devices (bluez5) report them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    /// Its index on the card (`SPA_PARAM_PROFILE_index`): what a write
    /// names.
    pub index: i32,
    /// Its name, unique on the card (`a2dp-sink`, `output:analog-stereo`,
    /// `off`).
    pub name: String,
    /// A readable description (the name when the card gives none).
    pub description: String,
    /// The card's ranking of it: higher is better.
    pub priority: i32,
    /// Whether it can be used now.
    pub available: Availability,
}

impl Profile {
    /// Reads a `ParamProfile` object pod. `None` for anything else, or a
    /// profile without an index or name. Keys not read (`info`,
    /// `classes`, `save`) are skipped.
    pub fn parse(bytes: &[u8]) -> Option<Profile> {
        let properties = properties(bytes, sys::SPA_TYPE_OBJECT_ParamProfile)?;
        let (mut index, mut name, mut description) = (None, None, None);
        let (mut priority, mut available) = (0, Availability::Unknown);
        for p in properties {
            match p {
                (sys::SPA_PARAM_PROFILE_index, Read::Int(i)) => index = Some(i),
                (sys::SPA_PARAM_PROFILE_name, Read::Text(n)) => name = Some(n),
                (sys::SPA_PARAM_PROFILE_description, Read::Text(d)) => description = Some(d),
                (sys::SPA_PARAM_PROFILE_priority, Read::Int(p)) => priority = p,
                (sys::SPA_PARAM_PROFILE_available, Read::Id(id)) => {
                    available = Availability::of(id);
                }
                _ => {}
            }
        }
        let name = name?;
        Some(Profile {
            index: index?,
            description: description
                .filter(|d| !d.is_empty())
                .unwrap_or_else(|| name.clone()),
            name,
            priority,
            available,
        })
    }
}

/// (audio-routing) The `Profile` pod that makes profile `index` a card's
/// profile and asks the session manager to keep it (`save: true`): what
/// `wpctl set-profile` and `pactl set-card-profile` send.
pub fn select_profile_pod(index: i32) -> Result<Vec<u8>, String> {
    serialize(&Value::Object(Object {
        type_: sys::SPA_TYPE_OBJECT_ParamProfile,
        id: sys::SPA_PARAM_Profile,
        properties: vec![
            Property::new(sys::SPA_PARAM_PROFILE_index, Value::Int(index)),
            Property::new(sys::SPA_PARAM_PROFILE_save, Value::Bool(true)),
        ],
    }))
}

/// The node name in a `default` metadata value: `{ "name": "…" }`
/// (`Spa:String:JSON`). `None` when it is not that shape.
pub fn default_name(value: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(value).ok()?;
    v.get("name")?.as_str().map(str::to_owned)
}

/// The `default` metadata value naming node `name`.
pub fn default_value(name: &str) -> String {
    serde_json::json!({ "name": name }).to_string()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use pipewire::spa::pod::deserialize::PodDeserializer;

    /// (review) Any program that makes a node in PipeWire writes its
    /// params, and the daemon passes on what is inside them unread. The
    /// parser panicked on these, in a callback C calls: the shell aborted.
    #[test]
    fn a_malformed_param_is_no_param() {
        let bytes = |w: &[u32]| -> Vec<u8> { w.iter().flat_map(|x| x.to_ne_bytes()).collect() };
        let (object, props) = (sys::SPA_TYPE_Object, sys::SPA_TYPE_OBJECT_Props);
        // A choice whose values are 0 bytes each.
        let choice = [
            40,
            object,
            props,
            2,
            1,
            0,
            16,
            sys::SPA_TYPE_Choice,
            0,
            0,
            0,
            4,
        ];
        // A pointer with no pointer in it.
        let pointer = [32, object, props, 2, 1, 0, 8, sys::SPA_TYPE_Pointer, 0, 0];
        // Structs in structs, deeper than a stack holds.
        let mut deep: Vec<u32> = Vec::new();
        for left in (0..200_000u32).rev() {
            deep.extend([left * 8, sys::SPA_TYPE_Struct]);
        }
        let mut nested = vec![(deep.len() * 4 + 16) as u32, object, props, 2, 1, 0];
        nested.extend(deep);
        for pod in [&choice[..], &pointer[..], &nested[..]] {
            let b = bytes(pod);
            let r = std::thread::Builder::new()
                .stack_size(512 * 1024)
                .spawn(move || (Props::parse(&b), Route::parse(&b), Profile::parse(&b)))
                .unwrap()
                .join();
            let r = r.expect("no panic");
            assert!(r.1.is_none() && r.2.is_none());
            assert!(r.0.is_none_or(|p| p == Props::default()));
        }
    }

    #[test]
    fn props_round_trip() {
        let p = Props {
            channel_volumes: Some(vec![0.125, 0.5]),
            volume: Some(1.0),
            mute: Some(true),
        };
        let bytes = p.to_pod().unwrap();
        assert_eq!(Props::parse(&bytes), Some(p));
        let only_mute = Props {
            mute: Some(false),
            ..Props::default()
        };
        assert_eq!(Props::parse(&only_mute.to_pod().unwrap()), Some(only_mute));
    }

    #[test]
    fn props_parse_ignores_other_keys_and_rejects_other_objects() {
        // A Props object with keys we do not read (softVolumes, a params
        // struct) as a real adapter node sends it.
        let value = Value::Object(Object {
            type_: sys::SPA_TYPE_OBJECT_Props,
            id: sys::SPA_PARAM_Props,
            properties: vec![
                Property::new(
                    sys::SPA_PROP_softVolumes,
                    Value::ValueArray(ValueArray::Float(vec![1.0])),
                ),
                Property::new(
                    sys::SPA_PROP_params,
                    Value::Struct(vec![
                        Value::String("monitor.channel-volumes".into()),
                        Value::Bool(true),
                    ]),
                ),
                Property::new(sys::SPA_PROP_mute, Value::Bool(true)),
            ],
        });
        let bytes = PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &value)
            .unwrap()
            .0
            .into_inner();
        assert_eq!(
            Props::parse(&bytes),
            Some(Props {
                mute: Some(true),
                ..Props::default()
            })
        );
        let other = Value::Object(Object {
            type_: sys::SPA_TYPE_OBJECT_Format,
            id: sys::SPA_PARAM_Format,
            properties: vec![],
        });
        let bytes = PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &other)
            .unwrap()
            .0
            .into_inner();
        assert_eq!(Props::parse(&bytes), None);
        assert_eq!(Props::parse(b"not a pod"), None);
        assert_eq!(Props::parse(&[]), None);
    }

    #[test]
    fn route_pods() {
        // A Route as ACP reports it: more keys than we read.
        let value = Value::Object(Object {
            type_: sys::SPA_TYPE_OBJECT_ParamRoute,
            id: sys::SPA_PARAM_Route,
            properties: vec![
                Property::new(sys::SPA_PARAM_ROUTE_index, Value::Int(3)),
                Property::new(
                    sys::SPA_PARAM_ROUTE_direction,
                    Value::Id(pipewire::spa::utils::Id(sys::SPA_DIRECTION_OUTPUT)),
                ),
                Property::new(sys::SPA_PARAM_ROUTE_device, Value::Int(1)),
                Property::new(
                    sys::SPA_PARAM_ROUTE_name,
                    Value::String("analog-output-headphones".into()),
                ),
                Property::new(
                    sys::SPA_PARAM_ROUTE_props,
                    Props {
                        channel_volumes: Some(vec![0.5, 0.5]),
                        ..Props::default()
                    }
                    .to_value(),
                ),
            ],
        });
        let bytes = serialize(&value).unwrap();
        let route = Route::parse(&bytes).unwrap();
        assert_eq!(
            route,
            Route {
                index: 3,
                device: 1
            }
        );
        // Not a route, or a route missing what a write needs.
        assert_eq!(Route::parse(&Props::default().to_pod().unwrap()), None);
        let partial = Value::Object(Object {
            type_: sys::SPA_TYPE_OBJECT_ParamRoute,
            id: sys::SPA_PARAM_Route,
            properties: vec![Property::new(sys::SPA_PARAM_ROUTE_index, Value::Int(3))],
        });
        assert_eq!(Route::parse(&serialize(&partial).unwrap()), None);

        // The write: index, device, the props and save, as pipewire-pulse
        // builds it.
        let props = Props {
            channel_volumes: Some(vec![0.125, 0.125]),
            mute: Some(false),
            ..Props::default()
        };
        let bytes = route.write_pod(&props).unwrap();
        let (_, Value::Object(obj)) = PodDeserializer::deserialize_any_from(&bytes).unwrap() else {
            panic!("not an object");
        };
        assert_eq!(obj.type_, sys::SPA_TYPE_OBJECT_ParamRoute);
        assert_eq!(obj.id, sys::SPA_PARAM_Route);
        let keys: Vec<u32> = obj.properties.iter().map(|p| p.key).collect();
        assert_eq!(
            keys,
            [
                sys::SPA_PARAM_ROUTE_index,
                sys::SPA_PARAM_ROUTE_device,
                sys::SPA_PARAM_ROUTE_props,
                sys::SPA_PARAM_ROUTE_save
            ]
        );
        assert_eq!(obj.properties[0].value, Value::Int(3));
        assert_eq!(obj.properties[1].value, Value::Int(1));
        assert_eq!(obj.properties[3].value, Value::Bool(true));
        let inner = serialize(&obj.properties[2].value).unwrap();
        assert_eq!(Props::parse(&inner), Some(props));
    }

    /// An `EnumProfile` item as ACP and bluez5 emit it: every key, the
    /// `info` and `classes` structs among them.
    fn profile_value(index: i32, name: &str, available: u32, id: u32) -> Value {
        use pipewire::spa::utils::Id;
        Value::Object(Object {
            type_: sys::SPA_TYPE_OBJECT_ParamProfile,
            id,
            properties: vec![
                Property::new(sys::SPA_PARAM_PROFILE_index, Value::Int(index)),
                Property::new(sys::SPA_PARAM_PROFILE_name, Value::String(name.into())),
                Property::new(
                    sys::SPA_PARAM_PROFILE_description,
                    Value::String(format!("{name} description")),
                ),
                Property::new(sys::SPA_PARAM_PROFILE_priority, Value::Int(index * 10)),
                Property::new(sys::SPA_PARAM_PROFILE_available, Value::Id(Id(available))),
                Property::new(
                    sys::SPA_PARAM_PROFILE_info,
                    Value::Struct(vec![
                        Value::Int(1),
                        Value::String("profile.is-pro".into()),
                        Value::String("false".into()),
                    ]),
                ),
                Property::new(
                    sys::SPA_PARAM_PROFILE_classes,
                    Value::Struct(vec![
                        Value::Int(1),
                        Value::Struct(vec![
                            Value::String("Audio/Sink".into()),
                            Value::Int(1),
                            Value::String("card.profile.devices".into()),
                            Value::ValueArray(ValueArray::Int(vec![0])),
                        ]),
                    ]),
                ),
                Property::new(sys::SPA_PARAM_PROFILE_save, Value::Bool(false)),
            ],
        })
    }

    /// (audio-routing) A card's profile param as the daemon sends it: an
    /// available profile, an `EnumProfile` item or the `Profile` in use
    /// (`id`).
    pub(crate) fn profile_bytes(index: i32, name: &str, id: u32) -> Vec<u8> {
        serialize(&profile_value(
            index,
            name,
            sys::SPA_PARAM_AVAILABILITY_yes,
            id,
        ))
        .unwrap()
    }

    #[test]
    fn profile_pods() {
        let bytes = serialize(&profile_value(
            2,
            "a2dp-sink",
            sys::SPA_PARAM_AVAILABILITY_yes,
            sys::SPA_PARAM_EnumProfile,
        ))
        .unwrap();
        assert_eq!(
            Profile::parse(&bytes),
            Some(Profile {
                index: 2,
                name: "a2dp-sink".into(),
                description: "a2dp-sink description".into(),
                priority: 20,
                available: Availability::Yes,
            })
        );
        for (id, availability) in [
            (sys::SPA_PARAM_AVAILABILITY_no, Availability::No),
            (sys::SPA_PARAM_AVAILABILITY_unknown, Availability::Unknown),
            (7, Availability::Unknown),
        ] {
            let bytes = serialize(&profile_value(1, "x", id, sys::SPA_PARAM_EnumProfile)).unwrap();
            assert_eq!(Profile::parse(&bytes).unwrap().available, availability);
        }
        // The card's active `Profile`: the same object, its index read.
        let bytes = serialize(&profile_value(
            3,
            "headset-head-unit",
            sys::SPA_PARAM_AVAILABILITY_yes,
            sys::SPA_PARAM_Profile,
        ))
        .unwrap();
        assert_eq!(Profile::parse(&bytes).map(|p| p.index), Some(3));
        // No description: the name stands in.
        let bare = Value::Object(Object {
            type_: sys::SPA_TYPE_OBJECT_ParamProfile,
            id: sys::SPA_PARAM_EnumProfile,
            properties: vec![
                Property::new(sys::SPA_PARAM_PROFILE_index, Value::Int(0)),
                Property::new(sys::SPA_PARAM_PROFILE_name, Value::String("off".into())),
            ],
        });
        assert_eq!(
            Profile::parse(&serialize(&bare).unwrap()),
            Some(Profile {
                index: 0,
                name: "off".into(),
                description: "off".into(),
                priority: 0,
                available: Availability::Unknown,
            })
        );
        // Another object, no pod, or a profile missing its index or name.
        assert_eq!(Profile::parse(&Props::default().to_pod().unwrap()), None);
        assert_eq!(Profile::parse(b"not a pod"), None);
        assert_eq!(Profile::parse(&[]), None);
        for key in [sys::SPA_PARAM_PROFILE_index, sys::SPA_PARAM_PROFILE_name] {
            let Value::Object(mut obj) = profile_value(1, "x", 0, sys::SPA_PARAM_EnumProfile)
            else {
                unreachable!()
            };
            obj.properties.retain(|p| p.key != key);
            assert_eq!(
                Profile::parse(&serialize(&Value::Object(obj)).unwrap()),
                None
            );
        }

        // The write: index and save, nothing else.
        let bytes = select_profile_pod(3).unwrap();
        let (_, Value::Object(obj)) = PodDeserializer::deserialize_any_from(&bytes).unwrap() else {
            panic!("not an object");
        };
        assert_eq!(obj.type_, sys::SPA_TYPE_OBJECT_ParamProfile);
        assert_eq!(obj.id, sys::SPA_PARAM_Profile);
        let keys: Vec<u32> = obj.properties.iter().map(|p| p.key).collect();
        assert_eq!(
            keys,
            [sys::SPA_PARAM_PROFILE_index, sys::SPA_PARAM_PROFILE_save]
        );
        assert_eq!(obj.properties[0].value, Value::Int(3));
        assert_eq!(obj.properties[1].value, Value::Bool(true));
    }

    #[test]
    fn default_metadata_values() {
        assert_eq!(
            default_name(r#"{"name":"alsa_output.pci"}"#).as_deref(),
            Some("alsa_output.pci")
        );
        assert_eq!(default_name(r#"{ "name": "x" }"#).as_deref(), Some("x"));
        assert_eq!(default_name("not json"), None);
        assert_eq!(default_name(r#"{"other":1}"#), None);
        assert_eq!(
            default_name(&default_value("a \"quoted\" name")).as_deref(),
            Some("a \"quoted\" name")
        );
    }
}
