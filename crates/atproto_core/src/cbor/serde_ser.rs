//! Serde `Serializer` targeting `DrislValue` and canonical DRISL-CBOR bytes.

use std::collections::BTreeMap;
use std::fmt;

use serde::ser::{
    self, Serialize, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant,
    SerializeTuple, SerializeTupleStruct, SerializeTupleVariant, Serializer,
};

use crate::cbor::{DrislValue, to_drisl_cbor};
use crate::cid::{CID_SERDE_NEWTYPE, CidV1};
use crate::error::{AtprotoError, Result};

impl ser::Error for AtprotoError {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        AtprotoError::Cbor(msg.to_string())
    }
}

/// Serializes any `Serialize` value into a `DrislValue`.
pub fn to_drisl_value<T: Serialize + ?Sized>(value: &T) -> Result<DrislValue> {
    value.serialize(DrislSerializer)
}

/// Serializes any `Serialize` value directly into canonical DRISL-CBOR bytes.
pub fn to_drisl_cbor_serde<T: Serialize + ?Sized>(value: &T) -> Result<Vec<u8>> {
    let drisl = to_drisl_value(value)?;
    to_drisl_cbor(&drisl)
}

/// Non-human-readable Serde serializer emitting ATProto `DrislValue`.
pub struct DrislSerializer;

impl Serializer for DrislSerializer {
    type Ok = DrislValue;
    type Error = AtprotoError;

    type SerializeSeq = SeqSerializer;
    type SerializeTuple = SeqSerializer;
    type SerializeTupleStruct = SeqSerializer;
    type SerializeTupleVariant = TupleVariantSerializer;
    type SerializeMap = MapSerializer;
    type SerializeStruct = StructSerializer;
    type SerializeStructVariant = StructVariantSerializer;

    fn is_human_readable(&self) -> bool {
        false
    }

    fn serialize_bool(self, v: bool) -> Result<DrislValue> {
        Ok(DrislValue::Bool(v))
    }

    fn serialize_i8(self, v: i8) -> Result<DrislValue> {
        Ok(DrislValue::Integer(i64::from(v)))
    }

    fn serialize_i16(self, v: i16) -> Result<DrislValue> {
        Ok(DrislValue::Integer(i64::from(v)))
    }

    fn serialize_i32(self, v: i32) -> Result<DrislValue> {
        Ok(DrislValue::Integer(i64::from(v)))
    }

    fn serialize_i64(self, v: i64) -> Result<DrislValue> {
        Ok(DrislValue::Integer(v))
    }

    fn serialize_u8(self, v: u8) -> Result<DrislValue> {
        Ok(DrislValue::Integer(i64::from(v)))
    }

    fn serialize_u16(self, v: u16) -> Result<DrislValue> {
        Ok(DrislValue::Integer(i64::from(v)))
    }

    fn serialize_u32(self, v: u32) -> Result<DrislValue> {
        Ok(DrislValue::Integer(i64::from(v)))
    }

    fn serialize_u64(self, v: u64) -> Result<DrislValue> {
        i64::try_from(v)
            .map(DrislValue::Integer)
            .map_err(|_| AtprotoError::IntegerOutOfRange)
    }

    fn serialize_f32(self, _v: f32) -> Result<DrislValue> {
        Err(AtprotoError::FloatsNotAllowed)
    }

    fn serialize_f64(self, _v: f64) -> Result<DrislValue> {
        Err(AtprotoError::FloatsNotAllowed)
    }

    fn serialize_char(self, v: char) -> Result<DrislValue> {
        Ok(DrislValue::String(v.to_string()))
    }

    fn serialize_str(self, v: &str) -> Result<DrislValue> {
        Ok(DrislValue::String(v.to_owned()))
    }

    fn serialize_bytes(self, v: &[u8]) -> Result<DrislValue> {
        Ok(DrislValue::Bytes(v.to_vec()))
    }

    fn serialize_none(self) -> Result<DrislValue> {
        Ok(DrislValue::Null)
    }

    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<DrislValue> {
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<DrislValue> {
        Ok(DrislValue::Null)
    }

    fn serialize_unit_struct(self, _name: &'static str) -> Result<DrislValue> {
        Ok(DrislValue::Null)
    }

    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
    ) -> Result<DrislValue> {
        Ok(DrislValue::String(variant.to_owned()))
    }

    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        name: &'static str,
        value: &T,
    ) -> Result<DrislValue> {
        if name == CID_SERDE_NEWTYPE {
            match value.serialize(self)? {
                DrislValue::Bytes(raw) => Ok(DrislValue::Link(CidV1::from_bytes(&raw)?)),
                _ => Err(AtprotoError::Cid(
                    "expected raw bytes for CID newtype serialization".to_owned(),
                )),
            }
        } else {
            value.serialize(self)
        }
    }

    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<DrislValue> {
        let mut map = BTreeMap::new();
        map.insert(variant.to_owned(), value.serialize(self)?);
        Ok(DrislValue::Map(map))
    }

    fn serialize_seq(self, len: Option<usize>) -> Result<SeqSerializer> {
        Ok(SeqSerializer {
            items: Vec::with_capacity(len.unwrap_or(0)),
        })
    }

    fn serialize_tuple(self, len: usize) -> Result<SeqSerializer> {
        self.serialize_seq(Some(len))
    }

    fn serialize_tuple_struct(self, _name: &'static str, len: usize) -> Result<SeqSerializer> {
        self.serialize_seq(Some(len))
    }

    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<TupleVariantSerializer> {
        Ok(TupleVariantSerializer {
            variant: variant.to_owned(),
            items: Vec::with_capacity(len),
        })
    }

    fn serialize_map(self, _len: Option<usize>) -> Result<MapSerializer> {
        Ok(MapSerializer {
            map: BTreeMap::new(),
            next_key: None,
        })
    }

    fn serialize_struct(self, _name: &'static str, _len: usize) -> Result<StructSerializer> {
        Ok(StructSerializer {
            map: BTreeMap::new(),
        })
    }

    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        variant: &'static str,
        _len: usize,
    ) -> Result<StructVariantSerializer> {
        Ok(StructVariantSerializer {
            variant: variant.to_owned(),
            map: BTreeMap::new(),
        })
    }
}

pub struct SeqSerializer {
    items: Vec<DrislValue>,
}

impl SerializeSeq for SeqSerializer {
    type Ok = DrislValue;
    type Error = AtprotoError;

    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<()> {
        self.items.push(value.serialize(DrislSerializer)?);
        Ok(())
    }

    fn end(self) -> Result<DrislValue> {
        Ok(DrislValue::Array(self.items))
    }
}

impl SerializeTuple for SeqSerializer {
    type Ok = DrislValue;
    type Error = AtprotoError;

    fn serialize_element<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<()> {
        self.items.push(value.serialize(DrislSerializer)?);
        Ok(())
    }

    fn end(self) -> Result<DrislValue> {
        Ok(DrislValue::Array(self.items))
    }
}

impl SerializeTupleStruct for SeqSerializer {
    type Ok = DrislValue;
    type Error = AtprotoError;

    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<()> {
        self.items.push(value.serialize(DrislSerializer)?);
        Ok(())
    }

    fn end(self) -> Result<DrislValue> {
        Ok(DrislValue::Array(self.items))
    }
}

pub struct TupleVariantSerializer {
    variant: String,
    items: Vec<DrislValue>,
}

impl SerializeTupleVariant for TupleVariantSerializer {
    type Ok = DrislValue;
    type Error = AtprotoError;

    fn serialize_field<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<()> {
        self.items.push(value.serialize(DrislSerializer)?);
        Ok(())
    }

    fn end(self) -> Result<DrislValue> {
        let mut map = BTreeMap::new();
        map.insert(self.variant, DrislValue::Array(self.items));
        Ok(DrislValue::Map(map))
    }
}

pub struct MapSerializer {
    map: BTreeMap<String, DrislValue>,
    next_key: Option<String>,
}

impl SerializeMap for MapSerializer {
    type Ok = DrislValue;
    type Error = AtprotoError;

    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<()> {
        match key.serialize(DrislSerializer)? {
            DrislValue::String(s) => {
                self.next_key = Some(s);
                Ok(())
            }
            _ => Err(AtprotoError::Cbor(
                "DRISL-CBOR map keys must serialize to strings".to_owned(),
            )),
        }
    }

    fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<()> {
        let key = self
            .next_key
            .take()
            .ok_or_else(|| AtprotoError::Cbor("serialize_value called before serialize_key".to_owned()))?;
        self.map.insert(key, value.serialize(DrislSerializer)?);
        Ok(())
    }

    fn end(self) -> Result<DrislValue> {
        Ok(DrislValue::Map(self.map))
    }
}

pub struct StructSerializer {
    map: BTreeMap<String, DrislValue>,
}

impl SerializeStruct for StructSerializer {
    type Ok = DrislValue;
    type Error = AtprotoError;

    fn serialize_field<T: ?Sized + Serialize>(&mut self, key: &'static str, value: &T) -> Result<()> {
        self.map
            .insert(key.to_owned(), value.serialize(DrislSerializer)?);
        Ok(())
    }

    fn end(self) -> Result<DrislValue> {
        Ok(DrislValue::Map(self.map))
    }
}

pub struct StructVariantSerializer {
    variant: String,
    map: BTreeMap<String, DrislValue>,
}

impl SerializeStructVariant for StructVariantSerializer {
    type Ok = DrislValue;
    type Error = AtprotoError;

    fn serialize_field<T: ?Sized + Serialize>(&mut self, key: &'static str, value: &T) -> Result<()> {
        self.map
            .insert(key.to_owned(), value.serialize(DrislSerializer)?);
        Ok(())
    }

    fn end(self) -> Result<DrislValue> {
        let mut outer = BTreeMap::new();
        outer.insert(self.variant, DrislValue::Map(self.map));
        Ok(DrislValue::Map(outer))
    }
}
