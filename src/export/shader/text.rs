//! Bounded shader text building and numeric formatting.

use super::{Cow, Error, Result, ShaderText};

impl ShaderText {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            value: String::new(),
            limit,
        }
    }

    pub(super) fn push(&mut self, value: &str) -> Result<()> {
        let length = self
            .value
            .len()
            .checked_add(value.len())
            .ok_or(Error::Overflow("shader text size"))?;
        if length > self.limit {
            return Err(Error::limit("shader text", length, self.limit));
        }
        self.value
            .try_reserve(value.len())
            .map_err(|_| Error::Allocation {
                kind: "shader text",
                requested: length,
            })?;
        self.value.push_str(value);
        Ok(())
    }

    pub(super) fn push_owned(&mut self, value: String) -> Result<()> {
        self.push(&value)
    }

    pub(super) fn push_cow(&mut self, value: Cow<'_, str>) -> Result<()> {
        self.push(value.as_ref())
    }

    pub(super) fn push_lossy(&mut self, value: &[u8]) -> Result<()> {
        self.push(String::from_utf8_lossy(value).as_ref())
    }

    pub(super) fn finish(self) -> String {
        self.value
    }
}

pub(super) fn format_python_float(value: f64) -> String {
    if value.is_nan() {
        "nan".to_owned()
    } else if value == f64::INFINITY {
        "inf".to_owned()
    } else if value == f64::NEG_INFINITY {
        "-inf".to_owned()
    } else {
        format!("{value:?}")
    }
}

pub(super) fn format_general(value: f64) -> String {
    if !value.is_finite() {
        return format_python_float(value);
    }
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0".to_owned()
        } else {
            "0".to_owned()
        };
    }
    let exponent = value.abs().log10().floor() as i32;
    if !(-4..6).contains(&exponent) {
        let mut text = format!("{value:.5e}");
        if let Some(e_position) = text.find('e') {
            let (mantissa, exponent_text) = text.split_at(e_position);
            let mantissa = mantissa.trim_end_matches('0').trim_end_matches('.');
            let exponent_value = exponent_text
                .get(1..)
                .and_then(|value| value.parse::<i32>().ok())
                .unwrap_or(exponent);
            text = format!("{mantissa}e{exponent_value:+03}");
        }
        text
    } else {
        let decimals = usize::try_from((5 - exponent).max(0)).unwrap_or(0);
        let text = format!("{value:.decimals$}");
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}
