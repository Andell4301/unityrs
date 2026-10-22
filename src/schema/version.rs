//! Parsing and ordering for Unity engine version strings.

use crate::{Error, Result};
use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum UnityVersionType {
    Alpha = 0,
    Beta = 1,
    China = 2,
    Final = 3,
    Patch = 4,
    Experimental = 5,
    Unknown = 255,
}

impl UnityVersionType {
    pub fn from_char(value: char) -> Self {
        match value.to_ascii_lowercase() {
            'a' => Self::Alpha,
            'b' => Self::Beta,
            'c' => Self::China,
            'f' => Self::Final,
            'p' => Self::Patch,
            'x' => Self::Experimental,
            _ => Self::Unknown,
        }
    }

    pub const fn as_char(self) -> char {
        match self {
            Self::Alpha => 'a',
            Self::Beta => 'b',
            Self::China => 'c',
            Self::Final => 'f',
            Self::Patch => 'p',
            Self::Experimental => 'x',
            Self::Unknown => 'u',
        }
    }
}

/// A Unity version ordered by major, minor, build, release type, then type
/// number.
#[derive(Debug, Clone)]
pub struct UnityVersion {
    pub major: u16,
    pub minor: u16,
    pub build: u16,
    pub release_type: UnityVersionType,
    pub type_number: u8,
    type_string: Option<String>,
    postfix: String,
}

impl UnityVersion {
    pub const fn new(
        major: u16,
        minor: u16,
        build: u16,
        release_type: UnityVersionType,
        type_number: u8,
    ) -> Self {
        Self {
            major,
            minor,
            build,
            release_type,
            type_number,
            type_string: None,
            postfix: String::new(),
        }
    }

    pub fn parse(value: &str) -> Result<Self> {
        value.parse()
    }

    pub const fn components(&self) -> (u16, u16, u16, u8, u8) {
        (
            self.major,
            self.minor,
            self.build,
            self.release_type as u8,
            self.type_number,
        )
    }

    pub const fn packed(&self) -> u64 {
        ((self.major as u64) << 48)
            | ((self.minor as u64) << 32)
            | ((self.build as u64) << 16)
            | ((self.release_type as u64) << 8)
            | self.type_number as u64
    }

    pub fn type_string(&self) -> &str {
        self.type_string
            .as_deref()
            .unwrap_or(match self.release_type {
                UnityVersionType::Alpha => "a",
                UnityVersionType::Beta => "b",
                UnityVersionType::China => "c",
                UnityVersionType::Final => "f",
                UnityVersionType::Patch => "p",
                UnityVersionType::Experimental => "x",
                UnityVersionType::Unknown => "u",
            })
    }

    pub fn postfix(&self) -> &str {
        &self.postfix
    }
}

impl FromStr for UnityVersion {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        let mut components = value.splitn(3, '.');
        let major_text = components
            .next()
            .ok_or_else(|| Error::parse(format!("invalid Unity version {value:?}")))?;
        let minor_text = components
            .next()
            .ok_or_else(|| Error::parse(format!("invalid Unity version {value:?}")))?;
        let tail = components
            .next()
            .ok_or_else(|| Error::parse(format!("invalid Unity version {value:?}")))?;

        let major = parse_component(major_text, "major", value)?;
        let minor = parse_component(minor_text, "minor", value)?;
        let build_len = tail.bytes().take_while(u8::is_ascii_digit).count();
        if build_len == 0 {
            return Err(Error::parse(format!(
                "invalid Unity version {value:?}: missing build number"
            )));
        }
        let build = parse_component(&tail[..build_len], "build", value)?;
        let suffix = &tail[build_len..];

        if suffix.is_empty() {
            return Ok(Self::new(major, minor, build, UnityVersionType::Final, 0));
        }

        let type_len = suffix
            .char_indices()
            .take_while(|(_, character)| !character.is_ascii_digit())
            .last()
            .map_or(0, |(index, character)| index + character.len_utf8());
        if type_len == 0 {
            return Err(Error::parse(format!(
                "invalid Unity version {value:?}: missing release type"
            )));
        }
        let type_text = &suffix[..type_len];
        let number_and_postfix = &suffix[type_len..];
        let number_len = number_and_postfix
            .bytes()
            .take_while(u8::is_ascii_digit)
            .count();
        let type_number = if number_len == 0 {
            0
        } else {
            number_and_postfix[..number_len]
                .parse::<u8>()
                .map_err(|_| {
                    Error::parse(format!(
                        "invalid Unity version {value:?}: release number is out of range"
                    ))
                })?
        };
        let postfix = number_and_postfix[number_len..].to_owned();
        let first_type_character = type_text.chars().next().ok_or_else(|| {
            Error::parse(format!(
                "invalid Unity version {value:?}: missing release type"
            ))
        })?;
        let release_type = UnityVersionType::from_char(first_type_character);
        let type_string = (release_type == UnityVersionType::Unknown || type_text.len() != 1)
            .then(|| type_text.to_owned());

        Ok(Self {
            major,
            minor,
            build,
            release_type,
            type_number,
            type_string,
            postfix,
        })
    }
}

fn parse_component(text: &str, name: &str, original: &str) -> Result<u16> {
    text.parse::<u16>().map_err(|_| {
        Error::parse(format!(
            "invalid Unity version {original:?}: {name} component is out of range"
        ))
    })
}

impl PartialEq for UnityVersion {
    fn eq(&self, other: &Self) -> bool {
        self.components() == other.components()
    }
}

impl Eq for UnityVersion {}

impl std::hash::Hash for UnityVersion {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.components().hash(state);
    }
}

impl PartialOrd for UnityVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for UnityVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        self.components().cmp(&other.components())
    }
}

impl fmt::Display for UnityVersion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.major <= 5 && self.type_number == 0 && self.postfix.is_empty() {
            write!(formatter, "{}.{}.{}", self.major, self.minor, self.build)
        } else {
            write!(
                formatter,
                "{}.{}.{}{}{}{}",
                self.major,
                self.minor,
                self.build,
                self.type_string(),
                self.type_number,
                self.postfix
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_version_components_and_release_types() {
        let cases = [
            ("2018.1.1f2", (2018, 1, 1, 3, 2)),
            ("5.0.0", (5, 0, 0, 3, 0)),
            ("2020.3.12b1", (2020, 3, 12, 1, 1)),
            ("2019.4.28a3", (2019, 4, 28, 0, 3)),
            ("2022.3.62f2\n2", (2022, 3, 62, 3, 2)),
            ("2018.1.1z2", (2018, 1, 1, 255, 2)),
        ];
        for (text, expected) in cases {
            let parsed = UnityVersion::parse(text).unwrap();
            assert_eq!(parsed.components(), expected, "{text}");
        }
    }

    #[test]
    fn rejects_incomplete_or_overflowing_versions() {
        for text in ["", "2022", "2022.3", "2022.3.f1", "70000.1.1f1"] {
            assert!(UnityVersion::parse(text).is_err(), "{text}");
        }
    }
}
