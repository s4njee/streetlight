//! What goes over the wire must not change by accident (NOW-6): viewers and hosts of different
//! ages talk to each other. Messages are postcard, so a kind's number, the order of its fields and
//! their types are the protocol. `wire/v3.txt` has them for `streetlight/3`, which is finished and
//! never changes. `wire/v4.txt` has those of `streetlight/4`, which only grows, by kinds at the end
//! that both sides negotiate. After adding one:
//!   SL_WIRE_WRITE=1 cargo test -p streetlight-proto --test wire
use std::fmt::Write as _;

use serde::{Serialize, de::DeserializeOwned, ser::{self, Serializer}};
use streetlight_proto::control::*;
use streetlight_proto::media::{HEADER_LEN, MediaHeader, StreamKind};
use streetlight_proto::{cursor, transfer, video_caps};

/// Writes a value's layout instead of the value: `Start#4(StreamRequest{fps:u32})`.
struct Layout<'a>(&'a mut String);

#[derive(Debug)]
struct Never;
impl std::fmt::Display for Never { fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { f.write_str("no layout") } }
impl std::error::Error for Never {}
impl ser::Error for Never { fn custom<T: std::fmt::Display>(_: T) -> Self { Never } }

macro_rules! plain { ($($name:ident: $type:ty),*) => { $(fn $name(self, _: $type) -> Result<(), Never> { self.0.push_str(stringify!($type)); Ok(()) })* } }

impl<'a> Serializer for Layout<'a> {
    type Ok = ();
    type Error = Never;
    type SerializeSeq = Parts<'a>;
    type SerializeTuple = Parts<'a>;
    type SerializeTupleStruct = Parts<'a>;
    type SerializeTupleVariant = Parts<'a>;
    type SerializeMap = ser::Impossible<(), Never>;
    type SerializeStruct = Parts<'a>;
    type SerializeStructVariant = Parts<'a>;

    plain!(serialize_bool: bool, serialize_i8: i8, serialize_i16: i16, serialize_i32: i32, serialize_i64: i64, serialize_u8: u8,
        serialize_u16: u16, serialize_u32: u32, serialize_u64: u64, serialize_f32: f32, serialize_f64: f64, serialize_char: char,
        serialize_str: &str, serialize_bytes: &[u8]);
    fn serialize_none(self) -> Result<(), Never> { self.0.push_str("Option"); Ok(()) }
    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<(), Never> {
        self.0.push_str("Option<");
        value.serialize(Layout(self.0))?;
        self.0.push('>');
        Ok(())
    }
    fn serialize_unit(self) -> Result<(), Never> { self.0.push_str("()"); Ok(()) }
    fn serialize_unit_struct(self, name: &'static str) -> Result<(), Never> { self.0.push_str(name); Ok(()) }
    fn serialize_unit_variant(self, _: &'static str, n: u32, name: &'static str) -> Result<(), Never> { write!(self.0, "{name}#{n}").unwrap(); Ok(()) }
    fn serialize_newtype_struct<T: ?Sized + Serialize>(self, _: &'static str, value: &T) -> Result<(), Never> { value.serialize(self) }
    fn serialize_newtype_variant<T: ?Sized + Serialize>(self, _: &'static str, n: u32, name: &'static str, value: &T) -> Result<(), Never> {
        write!(self.0, "{name}#{n}(").unwrap();
        value.serialize(Layout(self.0))?;
        self.0.push(')');
        Ok(())
    }
    fn serialize_seq(self, _: Option<usize>) -> Result<Parts<'a>, Never> { Ok(Parts::open(self.0, "", '[', ']')) }
    fn serialize_tuple(self, _: usize) -> Result<Parts<'a>, Never> { Ok(Parts::open(self.0, "", '(', ')')) }
    fn serialize_tuple_struct(self, name: &'static str, _: usize) -> Result<Parts<'a>, Never> { Ok(Parts::open(self.0, name, '(', ')')) }
    fn serialize_tuple_variant(self, _: &'static str, n: u32, name: &'static str, _: usize) -> Result<Parts<'a>, Never> { Ok(Parts::open(self.0, &format!("{name}#{n}"), '(', ')')) }
    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, Never> { Err(Never) }
    fn serialize_struct(self, name: &'static str, _: usize) -> Result<Parts<'a>, Never> { Ok(Parts::open(self.0, name, '{', '}')) }
    fn serialize_struct_variant(self, _: &'static str, n: u32, name: &'static str, _: usize) -> Result<Parts<'a>, Never> { Ok(Parts::open(self.0, &format!("{name}#{n}"), '{', '}')) }
}

struct Parts<'a> { out: &'a mut String, close: char, first: bool }

impl<'a> Parts<'a> {
    fn open(out: &'a mut String, name: &str, open: char, close: char) -> Self { out.push_str(name); out.push(open); Self { out, close, first: true } }
    fn add<T: ?Sized + Serialize>(&mut self, name: Option<&str>, value: &T) -> Result<(), Never> {
        if !std::mem::take(&mut self.first) { self.out.push_str(", "); }
        if let Some(name) = name { write!(self.out, "{name}: ").unwrap(); }
        value.serialize(Layout(self.out))
    }
    fn done(self) -> Result<(), Never> { self.out.push(self.close); Ok(()) }
}

macro_rules! unnamed { ($($kind:ident $add:ident),*) => { $(impl ser::$kind for Parts<'_> {
    type Ok = ();
    type Error = Never;
    fn $add<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Never> { self.add(None, value) }
    fn end(self) -> Result<(), Never> { self.done() }
})* } }
macro_rules! named { ($($kind:ident),*) => { $(impl ser::$kind for Parts<'_> {
    type Ok = ();
    type Error = Never;
    fn serialize_field<T: ?Sized + Serialize>(&mut self, name: &'static str, value: &T) -> Result<(), Never> { self.add(Some(name), value) }
    fn end(self) -> Result<(), Never> { self.done() }
})* } }
unnamed!(SerializeSeq serialize_element, SerializeTuple serialize_element, SerializeTupleStruct serialize_field, SerializeTupleVariant serialize_field);
named!(SerializeStruct, SerializeStructVariant);

/// The layout of one value: every byte 1 makes options present and lists one long.
fn layout<T: Serialize + DeserializeOwned>(start: &[u8]) -> Option<String> {
    let mut found = None;
    for fill in [1, 0] {
        let mut bytes = start.to_vec();
        bytes.resize(start.len() + 400, fill);
        if let Ok((value, _)) = postcard::take_from_bytes::<T>(&bytes) {
            let mut out = String::new();
            value.serialize(Layout(&mut out)).unwrap();
            found = Some(out);
            break;
        }
    }
    found
}

fn kinds<T: Serialize + DeserializeOwned>(out: &mut String, name: &str, first: u8, end: u8) {
    writeln!(out, "\n{name}").unwrap();
    for n in first..end {
        match layout::<T>(&[n]) { Some(layout) => writeln!(out, "  {layout}").unwrap(), None => break }
    }
}

fn check(name: &str, now: &str) {
    let path = format!("{}/tests/wire/{name}.txt", env!("CARGO_MANIFEST_DIR"));
    if std::env::var_os("SL_WIRE_WRITE").is_some() { std::fs::write(&path, now).unwrap(); }
    let kept = std::fs::read_to_string(&path).unwrap().replace('\r', "");
    for (kept, now) in kept.lines().zip(now.lines()) { assert_eq!(kept, now, "\n{name}: the wire format changed; see the top of wire.rs"); }
    assert_eq!(kept, now, "{name}: the wire format changed; see the top of wire.rs");
}

/// The kinds of `streetlight/3`; later ones are only sent after negotiating `streetlight/4`.
const V3_CLIENT: u8 = 9;
const V3_HOST: u8 = 9;

#[test]
fn v3() {
    assert_eq!(ALPN, b"streetlight/3");
    let mut out = String::from("streetlight/3\n");
    kinds::<ClientMsg>(&mut out, "ClientMsg", 0, V3_CLIENT);
    kinds::<HostMsg>(&mut out, "HostMsg", 0, V3_HOST);
    check("v3", &out);
}

#[test]
fn v4() {
    assert_eq!(DESKTOP_ALPN, b"streetlight/4");
    let mut out = String::from("streetlight/4, besides what is in v3.txt\n");
    kinds::<ClientMsg>(&mut out, "ClientMsg", V3_CLIENT, 255);
    kinds::<HostMsg>(&mut out, "HostMsg", V3_HOST, 255);
    macro_rules! all { ($($type:ty),*) => { $(kinds::<$type>(&mut out, stringify!($type), 0, 255);)* } }
    macro_rules! one { ($($type:ty),*) => { $(writeln!(out, "\n{}\n  {}", stringify!($type), layout::<$type>(&[]).unwrap()).unwrap();)* } }
    all!(InputEvent, Codec, ColorSpace, DisplayTarget, WakeRelayReply, MouseButton, PadKind, TouchPhase, ChatAction, ChatAuthor, ChatReply,
        ClipboardAction, ClipboardReply, ClipboardContent, cursor::Datagram, video_caps::VideoProfile,
        transfer::Contents, transfer::EntryKind, transfer::Direction, transfer::Action, transfer::Failure, transfer::Phase, transfer::Reply);
    one!(Feedback, ChatRequest, ClipboardRequest, cursor::Bitmap, transfer::Request, transfer::Manifest);
    check("v4", &out);
}

/// Media packets have a layout of their own, the same in both versions.
#[test]
fn media_header() {
    let header = MediaHeader { stream: StreamKind::Video, shard_index: 0x0102, frame_number: 0x0304_0506, data_shards: 0x0708, parity_shards: 0x090a,
        frame_bytes: 0x0b0c_0d0e, capture_us: 0x0f10_1112, shard_bytes: 0x1314, flags: 0x15 };
    let mut bytes = [0; HEADER_LEN];
    header.write(&mut bytes);
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    check("media", &format!("{hex}\n"));
}

/// Real messages, byte for byte: how postcard writes them is part of the protocol too.
#[test]
fn bytes_of_real_messages() {
    let hex = |bytes: Vec<u8>| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let caps = ClientCaps { codecs: vec![Codec::H264, Codec::Hevc], hdr: false, max_width: 3840, max_height: 2160, max_fps: 120, cursor_metadata: true, audio_channels: 2 };
    let out = [
        hex(encode(&ClientMsg::Hello { name: "iPad".into(), caps })),
        hex(encode(&ClientMsg::Ping { client_us: 300 })),
        hex(encode(&HostMsg::Welcome { host_name: "pc".into(), paired: true, host_version: "0.1.0".into() })),
        hex(encode(&HostMsg::Error("no".into()))),
        hex(encode(&InputEvent::MouseMove { dx: -3, dy: 200 })),
        hex(encode(&InputEvent::Key { code: 30, down: true })),
    ].join("\n");
    check("bytes", &format!("{out}\n"));
}
