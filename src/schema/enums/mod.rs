//! Open numeric enums used in Unity data.
//!
//! Unknown values stay representable because Unity adds new values regularly.

macro_rules! unity_numeric_type {
    (
        $(#[$meta:meta])*
        $vis:vis struct $name:ident {
            $($constant:ident = $value:expr => $label:literal,)*
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize)]
        #[repr(transparent)]
        $vis struct $name(pub i32);

        #[allow(non_upper_case_globals)]
        impl $name {
            $(pub const $constant: Self = Self($value);)*

            pub const fn value(self) -> i32 { self.0 }

            pub const fn name(self) -> Option<&'static str> {
                match self.0 {
                    $($value => Some($label),)*
                    _ => None,
                }
            }
        }

        impl From<i32> for $name {
            fn from(value: i32) -> Self { Self(value) }
        }

        impl From<$name> for i32 {
            fn from(value: $name) -> Self { value.0 }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                match self.name() {
                    Some(name) => formatter.write_str(name),
                    None => write!(formatter, "Unknown ({})", self.0),
                }
            }
        }
    };
}

mod audio;
mod classes;
mod graphics;
mod platform;
mod shader;
mod texture;

pub use audio::*;
pub use classes::*;
pub use graphics::*;
pub use platform::*;
pub use shader::*;
pub use texture::*;

pub type ClassId = ClassIDType;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_and_unknown_values_are_preserved() {
        assert_eq!(ClassIDType::TEXTURE2_D.value(), 28);
        assert_eq!(ClassIDType::TEXTURE2_D.name(), Some("Texture2D"));
        assert_eq!(ClassIDType(999_999).to_string(), "Unknown (999999)");
        assert_eq!(TextureFormat::RGBA32.value(), 4);
    }

    #[test]
    fn build_target_names_match_serialized_ids() {
        for (id, name) in [
            (12, "StandaloneBroadcom"),
            (15, "StandaloneGLES20Emu"),
            (39, "Lumin"),
            (40, "Stadia"),
            (41, "LinuxHeadlessSimulation"),
            (42, "GameCoreXboxSeries"),
            (43, "GameCoreXboxOne"),
            (44, "PS5"),
            (45, "EmbeddedLinux"),
            (46, "QNX"),
            (47, "VisionOS"),
            (48, "Switch2"),
            (49, "Kepler"),
        ] {
            assert_eq!(BuildTarget::from(id).name(), Some(name));
        }
    }
}
