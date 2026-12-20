//! owned by WP20: a JS-ordered string map (array-index keys first) for `Record<string, V>` (pre-work policy-settings-tray `ordmap.rs`).
//!
//! An insertion-ordered string map that orders keys like a JavaScript object, so a `Record<string, V>`
//! written by the TypeScript (`assignments`, `channels`, `headsetSettings`, `presets`) round-trips in the
//! same byte order: canonical array-index keys ("0", "10") first ascending, then the rest in insertion order.
//! Small by design (linear lookup); these maps hold a handful of entries.

use serde::de::{MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub struct OrdMap<V>(Vec<(String, V)>);

impl<V> Default for OrdMap<V> {
    fn default() -> Self {
        OrdMap(Vec::new())
    }
}

/// A JS "array index" property key: canonical decimal of an integer in 0..2^32-1.
fn array_index(k: &str) -> Option<u32> {
    if k.is_empty() || (k.len() > 1 && k.starts_with('0')) || !k.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    k.parse::<u32>().ok().filter(|n| *n != u32::MAX)
}

impl<V> OrdMap<V> {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn get(&self, key: &str) -> Option<&V> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
    pub fn iter(&self) -> impl Iterator<Item = (&str, &V)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v))
    }
    pub fn remove(&mut self, key: &str) -> Option<V> {
        let at = self.0.iter().position(|(k, _)| k == key)?;
        Some(self.0.remove(at).1)
    }
    /// `obj[key] = value`: an existing key keeps its place; a new one goes where JS puts it.
    pub fn insert(&mut self, key: String, value: V) {
        if let Some(slot) = self.0.iter_mut().find(|(k, _)| *k == key) {
            slot.1 = value;
            return;
        }
        match array_index(&key) {
            None => self.0.push((key, value)),
            Some(n) => {
                let at = self
                    .0
                    .iter()
                    .position(|(k, _)| array_index(k).is_none_or(|m| m > n))
                    .unwrap_or(self.0.len());
                self.0.insert(at, (key, value));
            }
        }
    }
}

impl<V: Serialize> Serialize for OrdMap<V> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut m = s.serialize_map(Some(self.0.len()))?;
        for (k, v) in &self.0 {
            m.serialize_entry(k, v)?;
        }
        m.end()
    }
}

impl<'de, V: Deserialize<'de>> Deserialize<'de> for OrdMap<V> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Vis<V>(std::marker::PhantomData<V>);
        impl<'de, V: Deserialize<'de>> Visitor<'de> for Vis<V> {
            type Value = OrdMap<V>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a map")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Self::Value, A::Error> {
                let mut out = OrdMap::new();
                // JSON.parse semantics: a repeated key keeps its first position and takes the last value;
                // the engine then orders integer keys first, which `insert` reproduces.
                while let Some((k, v)) = a.next_entry::<String, V>()? {
                    out.insert(k, v);
                }
                Ok(out)
            }
        }
        d.deserialize_map(Vis(std::marker::PhantomData))
    }
}
