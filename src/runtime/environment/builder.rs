//! Environment constructors and configuration.

use super::{
    AssetBundleKey, CompressionCodecRegistry, Environment, Limits, Result,
    set_entry_compression_codecs,
};

impl Environment {
    pub fn new() -> Self {
        Self::default()
    }

    pub const fn with_limits(limits: Limits) -> Self {
        Self {
            entries: Vec::new(),
            limits,
            loaded_bytes: 0,
            loaded_nodes: 0,
            asset_bundle_key: None,
            compression_codecs: None,
            type_tree_generator: None,
            asset_source: None,
        }
    }

    pub const fn with_key(limits: Limits, key: AssetBundleKey) -> Self {
        Self {
            entries: Vec::new(),
            limits,
            loaded_bytes: 0,
            loaded_nodes: 0,
            asset_bundle_key: Some(key),
            compression_codecs: None,
            type_tree_generator: None,
            asset_source: None,
        }
    }

    /// Creates an empty environment with custom bundle codecs.
    pub fn with_compression_codecs(limits: Limits, codecs: CompressionCodecRegistry) -> Self {
        let mut environment = Self::with_limits(limits);
        environment.compression_codecs = Some(codecs);
        environment
    }

    /// Creates a keyed environment with custom bundle codecs.
    pub fn with_key_and_compression_codecs(
        limits: Limits,
        key: AssetBundleKey,
        codecs: CompressionCodecRegistry,
    ) -> Self {
        let mut environment = Self::with_key(limits, key);
        environment.compression_codecs = Some(codecs);
        environment
    }

    pub fn from_bytes(data: Vec<u8>) -> Result<Self> {
        Self::from_named_bytes_with_limits("memory", data, Limits::default())
    }

    pub fn from_bytes_with_limits(data: Vec<u8>, limits: Limits) -> Result<Self> {
        Self::from_named_bytes_with_limits("memory", data, limits)
    }

    pub fn from_bytes_with_codecs(data: Vec<u8>, codecs: CompressionCodecRegistry) -> Result<Self> {
        Self::from_named_bytes_with_codecs_and_limits("memory", data, codecs, Limits::default())
    }

    pub fn from_named_bytes(name: impl Into<String>, data: Vec<u8>) -> Result<Self> {
        Self::from_named_bytes_with_limits(name, data, Limits::default())
    }

    pub fn from_named_bytes_with_limits(
        name: impl Into<String>,
        data: Vec<u8>,
        limits: Limits,
    ) -> Result<Self> {
        let mut environment = Self::with_limits(limits);
        environment.add_bytes(name, data)?;
        Ok(environment)
    }

    pub fn from_named_bytes_with_codecs(
        name: impl Into<String>,
        data: Vec<u8>,
        codecs: CompressionCodecRegistry,
    ) -> Result<Self> {
        Self::from_named_bytes_with_codecs_and_limits(name, data, codecs, Limits::default())
    }

    pub fn from_named_bytes_with_codecs_and_limits(
        name: impl Into<String>,
        data: Vec<u8>,
        codecs: CompressionCodecRegistry,
        limits: Limits,
    ) -> Result<Self> {
        let mut environment = Self::with_compression_codecs(limits, codecs);
        environment.add_bytes(name, data)?;
        Ok(environment)
    }

    pub fn from_named_bytes_with_key(
        name: impl Into<String>,
        data: Vec<u8>,
        key: impl Into<AssetBundleKey>,
    ) -> Result<Self> {
        let mut environment = Self::with_key(Limits::default(), key.into());
        environment.add_bytes(name, data)?;
        Ok(environment)
    }

    pub fn from_named_bytes_with_key_and_codecs(
        name: impl Into<String>,
        data: Vec<u8>,
        key: impl Into<AssetBundleKey>,
        codecs: CompressionCodecRegistry,
        limits: Limits,
    ) -> Result<Self> {
        let mut environment = Self::with_key_and_compression_codecs(limits, key.into(), codecs);
        environment.add_bytes(name, data)?;
        Ok(environment)
    }

    pub const fn limits(&self) -> Limits {
        self.limits
    }

    /// Returns the codecs used for bundle loading and saving.
    pub fn compression_codecs(&self) -> Option<&CompressionCodecRegistry> {
        self.compression_codecs.as_ref()
    }

    /// Applies bundle codecs to future loads and all loaded bundles.
    pub fn set_compression_codecs(&mut self, codecs: CompressionCodecRegistry) {
        for entry in &mut self.entries {
            set_entry_compression_codecs(entry, &codecs);
        }
        self.compression_codecs = Some(codecs);
    }
}
