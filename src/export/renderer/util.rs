//! Checked renderer fields, limits, class validation, and numeric formatting.

use super::{ClassIDType, Error, PPtr, Result, Value};

pub(super) fn required_i32(root: &Value, field: &str, kind: &'static str) -> Result<i32> {
    root.get(field)
        .and_then(Value::as_i32)
        .ok_or_else(|| Error::parse(format!("{kind} field {field} is missing or invalid")))
}

pub(super) fn required_pointer(root: &Value, field: &str, role: &'static str) -> Result<PPtr> {
    let value = root
        .get(field)
        .ok_or_else(|| Error::parse(format!("{role} field {field} is missing")))?;
    let pointer = PPtr::from_value(value)
        .map_err(|error| Error::parse(format!("{role} field {field} is invalid: {error}")))?;
    if pointer.is_null() {
        Err(Error::stream(format!("{role} reference is null")))
    } else {
        Ok(pointer)
    }
}

pub(super) fn optional_usize(value: Option<&Value>, kind: &'static str) -> Result<Option<usize>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let number = value
        .as_u64()
        .ok_or_else(|| Error::parse(format!("{kind} is negative or not an integer")))?;
    usize::try_from(number)
        .map(Some)
        .map_err(|_| Error::Overflow(kind))
}

pub(super) fn require_class(actual: i32, expected: ClassIDType, role: &str) -> Result<()> {
    if actual == expected.value() {
        Ok(())
    } else {
        Err(Error::parse(format!(
            "{role} reference resolved to class {actual}, expected {}",
            expected.value()
        )))
    }
}

pub(super) fn require_material_class(actual: i32) -> Result<()> {
    if actual == ClassIDType::MATERIAL.value() || actual == ClassIDType::PROCEDURAL_MATERIAL.value()
    {
        Ok(())
    } else {
        Err(Error::parse(format!(
            "material reference resolved to class {actual}, expected {}",
            ClassIDType::MATERIAL.value()
        )))
    }
}

pub(super) fn check_limit(kind: &'static str, actual: usize, limit: usize) -> Result<()> {
    if actual > limit {
        Err(Error::limit(kind, actual, limit))
    } else {
        Ok(())
    }
}

pub(super) fn finite_or_zero(value: f32) -> f32 {
    if value.is_finite() { value } else { 0.0 }
}

pub(super) fn format_error(_: std::fmt::Error) -> Error {
    Error::parse("failed to format material output")
}
