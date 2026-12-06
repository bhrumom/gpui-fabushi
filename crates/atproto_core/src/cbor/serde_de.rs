//! Serde `Deserializer` reading from `DrislValue` and strict DRISL-CBOR bytes.

use std::fmt;

use serde::de::{
    self, DeserializeOwned, DeserializeSeed, Deserializer, EnumAccess, IntoDeserializer, MapAccess,
    SeqAccess, VariantAccess, Visitor,
};

use crate::cbor::{DrislValue, from_drisl_cbor};
use crate::cid::CID_SERDE_NEWTYPE;
use crate::error::{AtprotoError, Result};

impl de::Error for AtprotoError {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        AtprotoError::Cbor(msg.to_string())
    }
}

/// Deserializes any `DeserializeOwned` type from a `DrislValue`.
pub fn from_drisl_value<T: DeserializeOwned>(value: DrislValue) -> Result<T> {
    T::deserialize(DrislDeserializer::new(value))
}

/// Decodes strict DRISL-CBOR bytes and deserializes directly into `T`.
pub fn from_drisl_cbor_serde<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    let val = from_drisl_cbor(bytes)?;
    from_drisl_value(val)
}

/// Non-human-readable Serde deserializer consuming an ATProto `DrislValue`.
pub struct DrislDeserializer {
    value: DrislValue,
}

impl DrislDeserializer {
    pub fn new(value: DrislValue) -> Self {
        Self { value }
    }
}

impl<'de> Deserializer<'de> for DrislDeserializer {
    type Error = AtprotoError;

    fn is_human_readable(&self) -> bool {
        false
    }

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        match self.value {
            DrislValue::Null => visitor.visit_unit(),
            DrislValue::Bool(b) => visitor.visit_bool(b),
            DrislValue::Integer(n) => visitor.visit_i64(n),
            DrislValue::Bytes(bytes) => visitor.visit_byte_buf(bytes),
            DrislValue::String(s) => visitor.visit_string(s),
            DrislValue::Link(cid) => visitor.visit_bytes(&cid.to_bytes()),
            DrislValue::Array(items) => visitor.visit_seq(DrislSeqAccess {
                iter: items.into_iter(),
            }),
            DrislValue::Map(map) => visitor.visit_map(DrislMapAccess {
                iter: map.into_iter(),
                pending_value: None,
            }),
        }
    }

    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        match self.value {
            DrislValue::Bool(b) => visitor.visit_bool(b),
            other => Err(AtprotoError::Cbor(format!("expected bool, got {other:?}"))),
        }
    }

    fn deserialize_i8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_i64(visitor)
    }

    fn deserialize_i16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_i64(visitor)
    }

    fn deserialize_i32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_i64(visitor)
    }

    fn deserialize_i64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        match self.value {
            DrislValue::Integer(n) => visitor.visit_i64(n),
            other => Err(AtprotoError::Cbor(format!("expected integer, got {other:?}"))),
        }
    }

    fn deserialize_u8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_u64(visitor)
    }

    fn deserialize_u16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_u64(visitor)
    }

    fn deserialize_u32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_u64(visitor)
    }

    fn deserialize_u64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        match self.value {
            DrislValue::Integer(n) if n >= 0 => visitor.visit_u64(n as u64),
            DrislValue::Integer(_) => Err(AtprotoError::IntegerOutOfRange),
            other => Err(AtprotoError::Cbor(format!(
                "expected unsigned integer, got {other:?}"
            ))),
        }
    }

    fn deserialize_f32<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value> {
        Err(AtprotoError::FloatsNotAllowed)
    }

    fn deserialize_f64<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value> {
        Err(AtprotoError::FloatsNotAllowed)
    }

    fn deserialize_char<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_string(visitor)
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_string(visitor)
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        match self.value {
            DrislValue::String(s) => visitor.visit_string(s),
            other => Err(AtprotoError::Cbor(format!("expected string, got {other:?}"))),
        }
    }

    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_byte_buf(visitor)
    }

    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        match self.value {
            DrislValue::Bytes(bytes) => visitor.visit_byte_buf(bytes),
            other => Err(AtprotoError::Cbor(format!("expected bytes, got {other:?}"))),
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        match self.value {
            DrislValue::Null => visitor.visit_none(),
            _ => visitor.visit_some(self),
        }
    }

    fn deserialize_unit<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        match self.value {
            DrislValue::Null => visitor.visit_unit(),
            other => Err(AtprotoError::Cbor(format!("expected null, got {other:?}"))),
        }
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value> {
        self.deserialize_unit(visitor)
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        visitor: V,
    ) -> Result<V::Value> {
        if name == CID_SERDE_NEWTYPE {
            match self.value {
                DrislValue::Link(cid) => visitor.visit_bytes(&cid.to_bytes()),
                other => Err(AtprotoError::Cid(format!(
                    "expected Tag-42 CID link, got {other:?}"
                ))),
            }
        } else {
            visitor.visit_newtype_struct(self)
        }
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        match self.value {
            DrislValue::Array(items) => visitor.visit_seq(DrislSeqAccess {
                iter: items.into_iter(),
            }),
            other => Err(AtprotoError::Cbor(format!("expected array, got {other:?}"))),
        }
    }

    fn deserialize_tuple<V: Visitor<'de>>(self, _len: usize, visitor: V) -> Result<V::Value> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _len: usize,
        visitor: V,
    ) -> Result<V::Value> {
        self.deserialize_seq(visitor)
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        match self.value {
            DrislValue::Map(map) => visitor.visit_map(DrislMapAccess {
                iter: map.into_iter(),
                pending_value: None,
            }),
            other => Err(AtprotoError::Cbor(format!("expected map, got {other:?}"))),
        }
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value> {
        self.deserialize_map(visitor)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value> {
        match self.value {
            DrislValue::String(variant) => visitor.visit_enum(variant.into_deserializer()),
            DrislValue::Map(mut map) if map.len() == 1 => {
                let Some((variant, payload)) = map.pop_first() else {
                    return Err(AtprotoError::Cbor("empty enum map".to_owned()));
                };
                visitor.visit_enum(DrislEnumAccess { variant, payload })
            }
            other => Err(AtprotoError::Cbor(format!(
                "expected enum string or single-entry map, got {other:?}"
            ))),
        }
    }

    fn deserialize_identifier<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        self.deserialize_string(visitor)
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value> {
        visitor.visit_unit()
    }
}

struct DrislSeqAccess {
    iter: std::vec::IntoIter<DrislValue>,
}

impl<'de> SeqAccess<'de> for DrislSeqAccess {
    type Error = AtprotoError;

    fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> Result<Option<T::Value>> {
        match self.iter.next() {
            Some(v) => seed.deserialize(DrislDeserializer::new(v)).map(Some),
            None => Ok(None),
        }
    }
}

struct DrislMapAccess {
    iter: std::collections::btree_map::IntoIter<String, DrislValue>,
    pending_value: Option<DrislValue>,
}

impl<'de> MapAccess<'de> for DrislMapAccess {
    type Error = AtprotoError;

    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> Result<Option<K::Value>> {
        match self.iter.next() {
            Some((k, v)) => {
                self.pending_value = Some(v);
                seed.deserialize(DrislDeserializer::new(DrislValue::String(k)))
                    .map(Some)
            }
            None => Ok(None),
        }
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value> {
        let v = self
            .pending_value
            .take()
            .ok_or_else(|| AtprotoError::Cbor("next_value called before next_key".to_owned()))?;
        seed.deserialize(DrislDeserializer::new(v))
    }
}

struct DrislEnumAccess {
    variant: String,
    payload: DrislValue,
}

impl<'de> EnumAccess<'de> for DrislEnumAccess {
    type Error = AtprotoError;
    type Variant = DrislVariantAccess;

    fn variant_seed<V: DeserializeSeed<'de>>(
        self,
        seed: V,
    ) -> Result<(V::Value, Self::Variant)> {
        let v = seed.deserialize(DrislDeserializer::new(DrislValue::String(self.variant)))?;
        Ok((v, DrislVariantAccess { payload: self.payload }))
    }
}

struct DrislVariantAccess {
    payload: DrislValue,
}

impl<'de> VariantAccess<'de> for DrislVariantAccess {
    type Error = AtprotoError;

    fn unit_variant(self) -> Result<()> {
        match self.payload {
            DrislValue::Null => Ok(()),
            other => Err(AtprotoError::Cbor(format!(
                "expected null for unit variant, got {other:?}"
            ))),
        }
    }

    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> Result<T::Value> {
        seed.deserialize(DrislDeserializer::new(self.payload))
    }

    fn tuple_variant<V: Visitor<'de>>(self, _len: usize, visitor: V) -> Result<V::Value> {
        DrislDeserializer::new(self.payload).deserialize_seq(visitor)
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value> {
        DrislDeserializer::new(self.payload).deserialize_map(visitor)
    }
}
