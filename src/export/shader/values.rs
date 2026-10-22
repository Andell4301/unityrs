//! Validated access to dynamic shader metadata.

use super::{Cow, Error, Limits, Result, SerializedShaderFloat, Value};

pub(super) fn required_field<'a>(value: &'a Value, name: &str) -> Result<&'a Value> {
    value
        .get(name)
        .ok_or_else(|| Error::parse(format!("shader value is missing field {name:?}")))
}

pub(super) fn optional_field<'a>(value: &'a Value, name: &str) -> Option<&'a Value> {
    value.get(name)
}

pub(super) fn required_array<'a>(
    value: &'a Value,
    name: &'static str,
    limits: &Limits,
) -> Result<&'a [Value]> {
    value_array(required_field(value, name)?, name, limits)
}

pub(super) fn value_array<'a>(
    value: &'a Value,
    kind: &'static str,
    limits: &Limits,
) -> Result<&'a [Value]> {
    let values = value
        .as_array()
        .ok_or_else(|| Error::parse(format!("{kind} is not an array")))?;
    checked_slice(values, kind, limits.max_collection_len)
}

pub(super) fn checked_slice<'a, T>(
    values: &'a [T],
    kind: &'static str,
    limit: usize,
) -> Result<&'a [T]> {
    if values.len() > limit {
        return Err(Error::limit(kind, values.len(), limit));
    }
    Ok(values)
}

pub(super) fn required_text<'a>(value: &'a Value, name: &str) -> Result<Cow<'a, str>> {
    value_text(required_field(value, name)?, name)
}

pub(super) fn optional_text<'a>(value: &'a Value, name: &str) -> Result<Option<Cow<'a, str>>> {
    optional_field(value, name)
        .map(|value| value_text(value, name))
        .transpose()
}

pub(super) fn value_text<'a>(value: &'a Value, kind: &str) -> Result<Cow<'a, str>> {
    match value {
        Value::String(value) => Ok(value.to_string_lossy()),
        Value::Bytes(value) => Ok(String::from_utf8_lossy(value)),
        _ => Err(Error::parse(format!("{kind} is not a string"))),
    }
}

pub(super) fn value_bytes<'a>(
    value: &'a Value,
    kind: &'static str,
    limit: usize,
) -> Result<Cow<'a, [u8]>> {
    value_byte_len(value, kind, limit)?;
    match value {
        Value::Bytes(value) => Ok(Cow::Borrowed(value)),
        Value::String(value) => Ok(Cow::Borrowed(value.as_bytes())),
        Value::Array(values) => {
            let mut output = reserve_vec(values.len(), kind)?;
            for value in values {
                let number = value
                    .as_u64()
                    .ok_or_else(|| Error::parse(format!("{kind} contains a non-byte value")))?;
                output.push(
                    u8::try_from(number)
                        .map_err(|_| Error::parse(format!("{kind} contains a value above 255")))?,
                );
            }
            Ok(Cow::Owned(output))
        }
        _ => Err(Error::parse(format!("{kind} is not a byte array"))),
    }
}

pub(super) fn value_byte_len(value: &Value, kind: &'static str, limit: usize) -> Result<usize> {
    let length = match value {
        Value::Bytes(value) => value.len(),
        Value::String(value) => value.len(),
        Value::Array(value) => value.len(),
        _ => return Err(Error::parse(format!("{kind} is not a byte array"))),
    };
    if length > limit {
        return Err(Error::limit(kind, length, limit));
    }
    Ok(length)
}

pub(super) fn required_i64(value: &Value, name: &str) -> Result<i64> {
    required_field(value, name)?
        .as_i64()
        .ok_or_else(|| Error::parse(format!("shader field {name:?} is not a signed integer")))
}

pub(super) fn optional_i64(value: &Value, name: &str) -> Result<Option<i64>> {
    optional_field(value, name)
        .map(|value| {
            value.as_i64().ok_or_else(|| {
                Error::parse(format!("shader field {name:?} is not a signed integer"))
            })
        })
        .transpose()
}

pub(super) fn required_i32(value: &Value, name: &str) -> Result<i32> {
    let number = required_field(value, name)?
        .as_i64()
        .ok_or_else(|| Error::parse(format!("shader field {name:?} is not an integer")))?;
    i32::try_from(number).map_err(|_| Error::parse(format!("shader field {name:?} exceeds i32")))
}

pub(super) fn required_usize(value: &Value, name: &str) -> Result<usize> {
    let number = required_field(value, name)?.as_u64().ok_or_else(|| {
        Error::parse(format!("shader field {name:?} is negative or non-integral"))
    })?;
    usize::try_from(number)
        .map_err(|_| Error::parse(format!("shader field {name:?} exceeds usize")))
}

fn required_f64(value: &Value, name: &str) -> Result<f64> {
    required_field(value, name)?
        .as_f64()
        .ok_or_else(|| Error::parse(format!("shader field {name:?} is not floating point")))
}

pub(super) fn optional_bool(value: &Value, name: &str) -> Result<Option<bool>> {
    optional_field(value, name)
        .map(|value| {
            value
                .as_bool()
                .ok_or_else(|| Error::parse(format!("shader field {name:?} is not boolean")))
        })
        .transpose()
}

pub(super) fn shader_float<'a>(value: &'a Value, name: &str) -> Result<SerializedShaderFloat<'a>> {
    parse_shader_float(required_field(value, name)?, name)
}

pub(super) fn optional_shader_float<'a>(
    value: &'a Value,
    name: &str,
) -> Result<Option<SerializedShaderFloat<'a>>> {
    optional_field(value, name)
        .map(|value| parse_shader_float(value, name))
        .transpose()
}

fn parse_shader_float<'a>(value: &'a Value, name: &str) -> Result<SerializedShaderFloat<'a>> {
    let (number, property) = if let Some(number) = value.as_f64() {
        (number, None)
    } else {
        let property = optional_text(value, "name")?.filter(|property| {
            let property = property.trim();
            !property.is_empty() && property != "<noninit>"
        });
        (required_f64(value, "val")?, property)
    };
    if !number.is_finite() {
        return Err(Error::parse(format!("shader field {name:?} is not finite")));
    }
    Ok(SerializedShaderFloat {
        value: number,
        property,
    })
}

pub(super) fn map_entries<'a>(
    value: &'a Value,
    kind: &'static str,
    limits: &Limits,
) -> Result<Vec<(&'a Value, &'a Value)>> {
    match value {
        Value::Map(entries) => {
            checked_slice(entries, kind, limits.max_collection_len)?;
            let mut output = reserve_vec(entries.len(), kind)?;
            output.extend(entries.iter().map(|(key, value)| (key, value)));
            Ok(output)
        }
        Value::Array(entries) => {
            checked_slice(entries, kind, limits.max_collection_len)?;
            let mut output = reserve_vec(entries.len(), kind)?;
            for entry in entries {
                let (key, value) = entry
                    .as_pair()
                    .ok_or_else(|| Error::parse(format!("{kind} contains a non-pair entry")))?;
                output.push((key, value));
            }
            Ok(output)
        }
        _ => Err(Error::parse(format!("{kind} is not a map"))),
    }
}

pub(super) fn numeric_sequence(
    value: &Value,
    kind: &'static str,
    limits: &Limits,
) -> Result<Vec<i32>> {
    match value {
        Value::Array(values) => {
            checked_slice(values, kind, limits.max_collection_len)?;
            let mut output = reserve_vec(values.len(), kind)?;
            for value in values {
                let number = value
                    .as_i64()
                    .ok_or_else(|| Error::parse(format!("{kind} contains a non-integer")))?;
                output.push(
                    i32::try_from(number)
                        .map_err(|_| Error::parse(format!("{kind} value exceeds i32")))?,
                );
            }
            Ok(output)
        }
        Value::Bytes(values) => {
            checked_slice(values, kind, limits.max_collection_len)?;
            let mut output = reserve_vec(values.len(), kind)?;
            output.extend(values.iter().map(|value| i32::from(*value)));
            Ok(output)
        }
        _ => Err(Error::parse(format!("{kind} is not an integer array"))),
    }
}

pub(super) fn sequence_len(value: &Value, kind: &'static str, limit: usize) -> Result<usize> {
    let length = match value {
        Value::Array(values) => values.len(),
        Value::Bytes(values) => values.len(),
        _ => return Err(Error::parse(format!("{kind} is not an array"))),
    };
    if length > limit {
        return Err(Error::limit(kind, length, limit));
    }
    Ok(length)
}

pub(super) fn nested_numeric_entry(
    value: &Value,
    index: usize,
    kind: &'static str,
    limit: usize,
) -> Result<usize> {
    let entry = match value {
        Value::Array(values) => {
            checked_slice(values, kind, limit)?;
            values.get(index).ok_or_else(|| {
                Error::parse(format!(
                    "{kind} index {index} exceeds count {}",
                    values.len()
                ))
            })?
        }
        Value::Bytes(values) => {
            checked_slice(values, kind, limit)?;
            return values.get(index).copied().map(usize::from).ok_or_else(|| {
                Error::parse(format!(
                    "{kind} index {index} exceeds count {}",
                    values.len()
                ))
            });
        }
        _ => return Err(Error::parse(format!("{kind} metadata is not an array"))),
    };
    let scalar = match entry {
        Value::Array(values) => {
            checked_slice(values, kind, limit)?;
            values
                .first()
                .ok_or_else(|| Error::parse(format!("{kind} nested array is empty")))?
        }
        Value::Bytes(values) => {
            checked_slice(values, kind, limit)?;
            return values
                .first()
                .copied()
                .map(usize::from)
                .ok_or_else(|| Error::parse(format!("{kind} nested byte array is empty")));
        }
        _ => entry,
    };
    let number = scalar
        .as_u64()
        .ok_or_else(|| Error::parse(format!("{kind} is negative or non-integral")))?;
    usize::try_from(number).map_err(|_| Error::parse(format!("{kind} exceeds usize")))
}

pub(super) fn reserve_vec<T>(count: usize, kind: &'static str) -> Result<Vec<T>> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(count)
        .map_err(|_| Error::Allocation {
            kind,
            requested: count,
        })?;
    Ok(values)
}
