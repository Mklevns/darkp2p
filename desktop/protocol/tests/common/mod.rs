//! Reading `test/vectors/*.json` with the crate's own JSON parser.
#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::OnceLock;

use protocol::bytes;
use protocol::json::{self, JsonObject, JsonValue};

pub fn vectors_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../test/vectors")
}

fn load(name: &str) -> JsonObject {
    let path = vectors_dir().join(name);
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    match json::parse_utf8(&bytes).expect("vector file parses") {
        JsonValue::Obj(o) => o,
        _ => panic!("{name} is not an object"),
    }
}

pub fn v3() -> &'static JsonObject {
    static ROOT: OnceLock<JsonObject> = OnceLock::new();
    ROOT.get_or_init(|| load("v3.json"))
}

pub fn android() -> &'static JsonObject {
    static ROOT: OnceLock<JsonObject> = OnceLock::new();
    ROOT.get_or_init(|| load("android-v3.json"))
}

pub fn list<'a>(root: &'a JsonObject, name: &str) -> Vec<&'a JsonObject> {
    root.get(name)
        .and_then(JsonValue::as_arr)
        .unwrap_or_else(|| panic!("{name} is not a list"))
        .iter()
        .map(|v| v.as_obj().expect("list of objects"))
        .collect()
}

pub trait Obj {
    fn field(&self, key: &str) -> &JsonValue;
    fn s(&self, key: &str) -> &str {
        self.field(key)
            .as_str()
            .unwrap_or_else(|| panic!("{key} is not text"))
    }
    fn int(&self, key: &str) -> i64 {
        self.field(key)
            .as_safe_integer()
            .unwrap_or_else(|| panic!("{key} is not an integer"))
    }
    fn hex(&self, key: &str) -> Vec<u8> {
        bytes::from_hex(self.s(key)).unwrap_or_else(|| panic!("{key} is not hex"))
    }
    fn arr(&self, key: &str) -> &[JsonValue] {
        self.field(key)
            .as_arr()
            .unwrap_or_else(|| panic!("{key} is not a list"))
    }
    fn obj(&self, key: &str) -> &JsonObject {
        self.field(key)
            .as_obj()
            .unwrap_or_else(|| panic!("{key} is not an object"))
    }
    fn boolean(&self, key: &str) -> bool {
        self.field(key)
            .as_bool()
            .unwrap_or_else(|| panic!("{key} is not a boolean"))
    }
}

impl Obj for JsonObject {
    fn field(&self, key: &str) -> &JsonValue {
        self.get(key).unwrap_or_else(|| panic!("missing {key}"))
    }
}

pub fn int(v: &JsonValue) -> i64 {
    v.as_safe_integer()
        .unwrap_or_else(|| panic!("{v:?} is not an integer"))
}

pub fn arr32(v: &[u8]) -> [u8; 32] {
    v.try_into().expect("32 bytes")
}
