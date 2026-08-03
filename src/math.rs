//! Unity math value types used by generated TypeTrees.

use crate::error::{Error, Result};
use crate::value::{Field, Value};

macro_rules! vector_type {
    ($name:ident { $($field:ident),+ $(,)? }, $length:expr) => {
        #[derive(Debug, Clone, Copy, Default, PartialEq)]
        pub struct $name {
            $(pub $field: f32,)+
        }

        impl $name {
            pub fn from_value(value: &Value) -> Result<Self> {
                Ok(Self {
                    $($field: required_f32(value, stringify!($field))?,)+
                })
            }

            pub fn to_value(self) -> Value {
                Value::Struct(vec![
                    $(Field::new(stringify!($field), Value::Float32(self.$field)),)+
                ])
            }
        }

        impl TryFrom<&Value> for $name {
            type Error = Error;

            fn try_from(value: &Value) -> Result<Self> {
                Self::from_value(value)
            }
        }

        impl From<$name> for [f32; $length] {
            fn from(value: $name) -> Self {
                [$(value.$field,)+]
            }
        }

        impl From<[f32; $length]> for $name {
            fn from(value: [f32; $length]) -> Self {
                let [$($field,)+] = value;
                Self { $($field,)+ }
            }
        }
    };
}

vector_type!(Vector2f { x, y }, 2);
vector_type!(Vector3f { x, y, z }, 3);
vector_type!(Vector4f { x, y, z, w }, 4);
vector_type!(Quaternionf { x, y, z, w }, 4);

pub type Float3 = Vector3f;
pub type Float4 = Vector4f;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Matrix3x4f {
    pub e00: f32,
    pub e01: f32,
    pub e02: f32,
    pub e03: f32,
    pub e10: f32,
    pub e11: f32,
    pub e12: f32,
    pub e13: f32,
    pub e20: f32,
    pub e21: f32,
    pub e22: f32,
    pub e23: f32,
}

impl Matrix3x4f {
    pub fn from_value(value: &Value) -> Result<Self> {
        Ok(Self {
            e00: required_f32(value, "e00")?,
            e01: required_f32(value, "e01")?,
            e02: required_f32(value, "e02")?,
            e03: required_f32(value, "e03")?,
            e10: required_f32(value, "e10")?,
            e11: required_f32(value, "e11")?,
            e12: required_f32(value, "e12")?,
            e13: required_f32(value, "e13")?,
            e20: required_f32(value, "e20")?,
            e21: required_f32(value, "e21")?,
            e22: required_f32(value, "e22")?,
            e23: required_f32(value, "e23")?,
        })
    }

    pub const fn rows(self) -> [[f32; 4]; 3] {
        [
            [self.e00, self.e01, self.e02, self.e03],
            [self.e10, self.e11, self.e12, self.e13],
            [self.e20, self.e21, self.e22, self.e23],
        ]
    }
}

impl TryFrom<&Value> for Matrix3x4f {
    type Error = Error;

    fn try_from(value: &Value) -> Result<Self> {
        Self::from_value(value)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Matrix4x4f {
    pub e00: f32,
    pub e01: f32,
    pub e02: f32,
    pub e03: f32,
    pub e10: f32,
    pub e11: f32,
    pub e12: f32,
    pub e13: f32,
    pub e20: f32,
    pub e21: f32,
    pub e22: f32,
    pub e23: f32,
    pub e30: f32,
    pub e31: f32,
    pub e32: f32,
    pub e33: f32,
}

impl Matrix4x4f {
    pub fn from_value(value: &Value) -> Result<Self> {
        Ok(Self {
            e00: required_f32(value, "e00")?,
            e01: required_f32(value, "e01")?,
            e02: required_f32(value, "e02")?,
            e03: required_f32(value, "e03")?,
            e10: required_f32(value, "e10")?,
            e11: required_f32(value, "e11")?,
            e12: required_f32(value, "e12")?,
            e13: required_f32(value, "e13")?,
            e20: required_f32(value, "e20")?,
            e21: required_f32(value, "e21")?,
            e22: required_f32(value, "e22")?,
            e23: required_f32(value, "e23")?,
            e30: required_f32(value, "e30")?,
            e31: required_f32(value, "e31")?,
            e32: required_f32(value, "e32")?,
            e33: required_f32(value, "e33")?,
        })
    }

    pub const fn rows(self) -> [[f32; 4]; 4] {
        [
            [self.e00, self.e01, self.e02, self.e03],
            [self.e10, self.e11, self.e12, self.e13],
            [self.e20, self.e21, self.e22, self.e23],
            [self.e30, self.e31, self.e32, self.e33],
        ]
    }
}

impl TryFrom<&Value> for Matrix4x4f {
    type Error = Error;

    fn try_from(value: &Value) -> Result<Self> {
        Self::from_value(value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorRgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Default for ColorRgba {
    fn default() -> Self {
        Self {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        }
    }
}

impl ColorRgba {
    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    pub fn from_value(value: &Value) -> Result<Self> {
        Ok(Self {
            r: required_f32(value, "r")?,
            g: required_f32(value, "g")?,
            b: required_f32(value, "b")?,
            a: required_f32(value, "a")?,
        })
    }

    pub fn from_rgba(value: u32) -> Self {
        Self {
            r: f32::from(((value >> 24) & 0xff) as u8) / 255.0,
            g: f32::from(((value >> 16) & 0xff) as u8) / 255.0,
            b: f32::from(((value >> 8) & 0xff) as u8) / 255.0,
            a: f32::from((value & 0xff) as u8) / 255.0,
        }
    }

    pub fn rgba(self) -> u32 {
        (channel_byte(self.r) << 24)
            | (channel_byte(self.g) << 16)
            | (channel_byte(self.b) << 8)
            | channel_byte(self.a)
    }

    pub fn to_value(self) -> Value {
        Value::Struct(vec![
            Field::new("r", Value::Float32(self.r)),
            Field::new("g", Value::Float32(self.g)),
            Field::new("b", Value::Float32(self.b)),
            Field::new("a", Value::Float32(self.a)),
        ])
    }
}

impl TryFrom<&Value> for ColorRgba {
    type Error = Error;

    fn try_from(value: &Value) -> Result<Self> {
        Self::from_value(value)
    }
}

fn required_f32(value: &Value, name: &str) -> Result<f32> {
    value
        .get(name)
        .and_then(Value::as_f32)
        .ok_or_else(|| Error::parse(format!("math value has no numeric {name} field")))
}

fn channel_byte(value: f32) -> u32 {
    (value * 255.0) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vectors_convert_to_and_from_dynamic_values() {
        let vector = Vector3f {
            x: 1.0,
            y: -2.5,
            z: 3.25,
        };
        assert_eq!(Vector3f::from_value(&vector.to_value()).unwrap(), vector);
        assert_eq!(<[f32; 3]>::from(vector), [1.0, -2.5, 3.25]);
    }

    #[test]
    fn color_packing_preserves_rgba_channel_order() {
        let color = ColorRgba::from_rgba(0x12_34_56_78);
        assert_eq!(color.rgba(), 0x12_34_56_78);
        assert_eq!(ColorRgba::default().rgba(), 0x0000_00ff);
    }
}
