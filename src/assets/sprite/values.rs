//! Checked access to sprite fields and vector values.

use super::*;

pub(super) fn parse_vector2(value: &Value) -> Result<[f32; 2]> {
    if let Some(values) = value.as_array() {
        return Ok([
            number_at(values, 0, "vector x")?,
            number_at(values, 1, "vector y")?,
        ]);
    }
    Ok([
        required_number(value, "x")? as f32,
        required_number(value, "y")? as f32,
    ])
}

pub(super) fn parse_vector3(value: &Value) -> Result<[f32; 3]> {
    if let Some(values) = value.as_array() {
        return Ok([
            number_at(values, 0, "vector x")?,
            number_at(values, 1, "vector y")?,
            number_at(values, 2, "vector z")?,
        ]);
    }
    Ok([
        required_number(value, "x")? as f32,
        required_number(value, "y")? as f32,
        required_number(value, "z")? as f32,
    ])
}

fn number_at(values: &[Value], index: usize, kind: &'static str) -> Result<f32> {
    let value = values
        .get(index)
        .ok_or_else(|| Error::parse(format!("{kind} is missing")))?;
    let number =
        numeric_value(value).ok_or_else(|| Error::parse(format!("{kind} is not numeric")))?;
    if !number.is_finite() || number < f64::from(f32::MIN) || number > f64::from(f32::MAX) {
        return Err(Error::parse(format!("{kind} is outside the f32 range")));
    }
    Ok(number as f32)
}

pub(super) fn required_field<'a>(value: &'a Value, name: &str) -> Result<&'a Value> {
    value
        .get(name)
        .ok_or_else(|| Error::parse(format!("Sprite value is missing field {name:?}")))
}

pub(super) fn required_number(value: &Value, name: &str) -> Result<f64> {
    let value = required_field(value, name)?;
    numeric_value(value)
        .ok_or_else(|| Error::parse(format!("Sprite field {name:?} is not numeric")))
}

fn numeric_value(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_i64().map(|value| value as f64))
        .or_else(|| value.as_u64().map(|value| value as f64))
}

pub(super) fn required_u32(value: &Value, name: &str) -> Result<u32> {
    required_field(value, name)?
        .as_u32()
        .ok_or_else(|| Error::parse(format!("Sprite field {name:?} is not a u32")))
}

pub(super) fn required_usize(value: &Value, name: &str) -> Result<usize> {
    let number = required_field(value, name)?
        .as_u64()
        .ok_or_else(|| Error::parse(format!("Sprite field {name:?} is not unsigned")))?;
    usize::try_from(number)
        .map_err(|_| Error::parse(format!("Sprite field {name:?} exceeds usize")))
}

pub(super) fn ensure_object(value: &Value, kind: &'static str) -> Result<()> {
    if matches!(value, Value::Struct(_) | Value::Object(_)) {
        Ok(())
    } else {
        Err(Error::parse(format!("{kind} is not an object")))
    }
}

pub(super) fn value_array<'a>(
    value: &'a Value,
    kind: &'static str,
    limit: usize,
) -> Result<&'a [Value]> {
    let values = value
        .as_array()
        .ok_or_else(|| Error::parse(format!("{kind} is not an array")))?;
    check_limit(kind, values.len(), limit)?;
    Ok(values)
}

pub(super) fn check_limit(kind: &'static str, actual: usize, limit: usize) -> Result<()> {
    if actual > limit {
        Err(Error::limit(kind, actual, limit))
    } else {
        Ok(())
    }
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
