//! SerializedFile loading, object access, mutation, and saving.

use super::{
    Arc, BuildTarget, ByteOrder, Error, Limits, ObjectInfo, ObjectRef, Range, Result,
    SerializedFile, TypeTree, TypeTreeDatabase, UnityVersion, Value, Writer, align_up,
    build_object_order, check_output_limit, object_in_order, pad_writer_to, parse_serialized,
    parse_serialized_source, populate_fallback_trees, typetree, usize_to_i64, usize_to_u32,
    write_external, write_len_i32, write_object_metadata, write_ordered_object_data,
    write_script_type, write_serialized_type, writer_with_capacity,
};

impl SerializedFile {
    pub fn from_bytes(data: Vec<u8>) -> Result<Self> {
        Self::from_bytes_with_limits(data, Limits::default())
    }

    pub fn from_bytes_with_limits(data: Vec<u8>, limits: Limits) -> Result<Self> {
        if data.len() > limits.max_input_size {
            return Err(Error::limit(
                "SerializedFile input size",
                data.len(),
                limits.max_input_size,
            ));
        }
        parse_serialized(data, limits)
    }

    pub(crate) fn from_shared_range(
        source: Arc<Vec<u8>>,
        source_range: Range<usize>,
        limits: Limits,
    ) -> Result<Self> {
        let input = source
            .get(source_range.clone())
            .ok_or_else(|| Error::parse("invalid shared SerializedFile source range"))?;
        if input.len() > limits.max_input_size {
            return Err(Error::limit(
                "SerializedFile input size",
                input.len(),
                limits.max_input_size,
            ));
        }
        parse_serialized_source(source, source_range, limits)
    }

    /// Parses an asset file, using `fallback_version` only when its metadata
    /// has no usable version. Saving retains the original version string.
    pub fn from_bytes_with_fallback_version(
        data: Vec<u8>,
        fallback_version: &str,
        limits: Limits,
    ) -> Result<Self> {
        let mut file = Self::from_bytes_with_limits(data, limits)?;
        file.set_fallback_unity_version(fallback_version)?;
        Ok(file)
    }

    pub fn raw_bytes(&self) -> &[u8] {
        self.source
            .get(self.source_range.clone())
            .unwrap_or_default()
    }

    pub fn limits(&self) -> Limits {
        self.limits
    }

    pub fn object_data<'a>(&self, object: &'a ObjectInfo) -> Result<&'a [u8]> {
        object.raw_data()
    }

    pub fn object(&self, path_id: i64) -> Option<&ObjectInfo> {
        self.objects.iter().find(|object| object.path_id == path_id)
    }

    pub fn object_mut(&mut self, path_id: i64) -> Option<&mut ObjectInfo> {
        self.objects
            .iter_mut()
            .find(|object| object.path_id == path_id)
    }

    fn object_index(&self, path_id: i64) -> Option<usize> {
        self.objects
            .iter()
            .position(|object| object.path_id == path_id)
    }

    pub(crate) fn object_fast(&self, path_id: i64) -> Option<&ObjectInfo> {
        self.objects
            .binary_search_by_key(&path_id, |object| object.path_id)
            .ok()
            .and_then(|index| self.objects.get(index))
            .or_else(|| self.object(path_id))
    }

    /// Returns a lazy handle to an object in this file.
    pub fn object_ref(&self, path_id: i64) -> Option<ObjectRef<'_>> {
        self.object(path_id)
            .map(|object| ObjectRef::new(object, self, None))
    }

    /// Iterates lazy handles in object-table order.
    pub fn object_refs(&self) -> impl ExactSizeIterator<Item = ObjectRef<'_>> + '_ {
        self.object_refs_in(None)
    }

    /// Iterates objects with an optional containing bundle for streamed resources.
    pub fn object_refs_in<'a>(
        &'a self,
        bundle: Option<&'a crate::UnityBundle>,
    ) -> impl ExactSizeIterator<Item = ObjectRef<'a>> + 'a {
        self.objects
            .iter()
            .map(move |object| ObjectRef::new(object, self, bundle))
    }

    /// Deserializes an object using its stored or built-in TypeTree.
    pub fn read_object_value(&self, path_id: i64) -> Result<Value> {
        let object = self
            .object(path_id)
            .ok_or_else(|| Error::parse(format!("object path ID {path_id} does not exist")))?;
        self.read_object_info_value(object)
    }

    /// Deserializes an already-located object.
    pub fn read_object_info_value(&self, object: &ObjectInfo) -> Result<Value> {
        let tree = self.type_tree(object).ok_or_else(|| {
            Error::parse(format!(
                "no TypeTree for object path ID {}, class {}",
                object.path_id, object.class_id
            ))
        })?;
        typetree::deserialize_with_options(
            object.raw_data()?,
            self.byte_order,
            tree,
            typetree::CodecOptions {
                limits: self.limits,
                require_exact_consumption: true,
                referenced_types: Some(self),
            },
        )
    }

    /// Replaces an object's payload without changing its metadata.
    pub fn write_object_value(&mut self, path_id: i64, value: &Value) -> Result<()> {
        let object_index = self
            .object_index(path_id)
            .ok_or_else(|| Error::parse(format!("object path ID {path_id} does not exist")))?;
        let object = self
            .objects
            .get(object_index)
            .ok_or_else(|| Error::parse(format!("object path ID {path_id} disappeared")))?;
        let tree = self.type_tree(object).ok_or_else(|| {
            Error::parse(format!(
                "no TypeTree for object path ID {path_id}, class {}",
                object.class_id
            ))
        })?;
        let encoded = typetree::serialize_with_options(
            value,
            self.byte_order,
            tree,
            typetree::CodecOptions {
                limits: self.limits,
                require_exact_consumption: true,
                referenced_types: Some(self),
            },
        )?;
        self.objects
            .get_mut(object_index)
            .ok_or_else(|| Error::parse(format!("object path ID {path_id} disappeared")))?
            .set_raw_data(encoded);
        Ok(())
    }

    pub fn type_tree(&self, object: &ObjectInfo) -> Option<&TypeTree> {
        let index = usize::try_from(object.type_index).ok()?;
        self.types.get(index)?.resolved_tree()
    }

    pub fn set_target_platform(&mut self, platform: impl Into<BuildTarget>) {
        let platform = platform.into();
        self.metadata_changed |= self.target_platform != platform;
        self.target_platform = platform;
    }

    /// Sets the effective engine version when the file's own metadata carries
    /// no parsable version, so an asset written without one takes the version
    /// of the bundle that contains it.
    ///
    /// Returns `false` and changes nothing when the file already records a
    /// version that parsed. On success it also loads built-in TypeTrees for
    /// that version into any type lacking one, which changes how objects
    /// subsequently deserialize. Nothing is written to disk: saving still emits
    /// the file's original version string.
    pub fn set_fallback_unity_version(&mut self, fallback_version: &str) -> Result<bool> {
        if self.parsed_unity_version.is_some() {
            return Ok(false);
        }
        let parsed = UnityVersion::parse(fallback_version)?;
        populate_fallback_trees(&mut self.types, Some(fallback_version))?;
        populate_fallback_trees(&mut self.ref_types, Some(fallback_version))?;
        self.parsed_unity_version = Some(parsed);
        Ok(true)
    }

    pub const fn effective_unity_version(&self) -> Option<&UnityVersion> {
        self.parsed_unity_version.as_ref()
    }

    /// Loads missing built-in TypeTrees from `database`.
    pub fn populate_type_trees_from(
        &mut self,
        database: &TypeTreeDatabase,
        unity_version: &UnityVersion,
    ) -> Result<usize> {
        let mut populated = 0usize;
        for serialized_type in self.types.iter_mut().chain(self.ref_types.iter_mut()) {
            if serialized_type.tree.is_some() || serialized_type.fallback_tree.is_some() {
                continue;
            }
            if let Some(tree) =
                database.lookup_type_tree(serialized_type.class_id, unity_version)?
            {
                serialized_type.fallback_tree = Some(tree);
                populated = populated
                    .checked_add(1)
                    .ok_or(Error::Overflow("populated TypeTree count"))?;
            }
        }
        if self.parsed_unity_version.is_none() {
            self.parsed_unity_version = Some(unity_version.clone());
        }
        Ok(populated)
    }

    /// Sets the target platform and serializes the file.
    pub fn with_target_platform(mut self, platform: u32) -> Result<Vec<u8>> {
        let platform = i32::try_from(platform).map_err(|_| Error::Overflow("target platform"))?;
        self.target_platform = BuildTarget(platform);
        self.save()
    }

    /// Include this file in [`crate::Environment::save_changed`] after editing
    /// public metadata directly. Object replacements are tracked automatically.
    pub fn mark_changed(&mut self) {
        self.metadata_changed = true;
    }

    pub fn is_changed(&self) -> bool {
        self.metadata_changed || self.objects.iter().any(ObjectInfo::is_changed)
    }

    /// Serializes metadata and object data using the original format version.
    pub fn save(&self) -> Result<Vec<u8>> {
        let format_version = self.header.format_version;
        let mut metadata = Writer::new(self.byte_order);

        if format_version >= 7 {
            metadata.write_cstring_bytes(self.unity_version.as_bytes())?;
        }
        if format_version >= 8 {
            metadata.write_i32(self.target_platform.0)?;
        }
        if format_version >= 13 {
            metadata.write_bool(self.enable_type_tree)?;
        }

        write_len_i32(&mut metadata, self.types.len(), "serialized type count")?;
        for serialized_type in &self.types {
            write_serialized_type(
                &mut metadata,
                serialized_type,
                format_version,
                self.enable_type_tree,
                false,
                self.limits,
            )?;
        }

        if (7..14).contains(&format_version) {
            metadata.write_i32(i32::from(self.big_id_enabled))?;
        }

        write_len_i32(&mut metadata, self.objects.len(), "object count")?;
        let object_order = build_object_order(&self.objects)?;
        let mut object_data_size = 0usize;
        for position in 0..self.objects.len() {
            let object = object_in_order(&self.objects, object_order.as_deref(), position)?;
            write_object_metadata(
                &mut metadata,
                object,
                format_version,
                self.big_id_enabled,
                object_data_size,
            )?;
            object_data_size = align_up(
                object_data_size
                    .checked_add(object.raw_data()?.len())
                    .ok_or(Error::Overflow("SerializedFile object data size"))?,
                8,
                "SerializedFile object data alignment",
            )?;
        }

        if format_version >= 11 {
            write_len_i32(&mut metadata, self.script_types.len(), "script type count")?;
            for script_type in &self.script_types {
                write_script_type(&mut metadata, script_type, format_version)?;
            }
        }

        write_len_i32(&mut metadata, self.externals.len(), "external count")?;
        for external in &self.externals {
            write_external(&mut metadata, external, format_version)?;
        }

        if format_version >= 20 {
            write_len_i32(&mut metadata, self.ref_types.len(), "reference type count")?;
            for serialized_type in &self.ref_types {
                write_serialized_type(
                    &mut metadata,
                    serialized_type,
                    format_version,
                    self.enable_type_tree,
                    true,
                    self.limits,
                )?;
            }
        }

        if format_version >= 26 {
            write_len_i32(
                &mut metadata,
                self.shared_subtrees.len(),
                "shared subtree count",
            )?;
            for handler in &self.shared_subtrees {
                handler.write(&mut metadata, &self.limits)?;
            }
        }

        if format_version >= 5 {
            let user_information = self.user_information.as_ref().ok_or_else(|| {
                Error::parse("format 5+ SerializedFile is missing user information")
            })?;
            metadata.write_cstring_bytes(user_information.as_bytes())?;
        }
        metadata.write_bytes(&self.metadata_tail)?;

        let metadata_bytes = metadata.into_inner();
        if metadata_bytes.len() > self.limits.max_decompressed_size {
            return Err(Error::limit(
                "SerializedFile metadata output",
                metadata_bytes.len(),
                self.limits.max_decompressed_size,
            ));
        }

        let mut output = if format_version >= 9 {
            let header_size = if format_version >= 22 {
                48usize
            } else {
                20usize
            };
            let data_offset = align_up(
                header_size
                    .checked_add(metadata_bytes.len())
                    .ok_or(Error::Overflow("SerializedFile data offset"))?,
                16,
                "SerializedFile data offset",
            )?;
            let file_size = data_offset
                .checked_add(object_data_size)
                .ok_or(Error::Overflow("SerializedFile size"))?;
            check_output_limit(file_size, self.limits)?;
            let capacity = file_size
                .checked_add(self.trailing_bytes.len())
                .ok_or(Error::Overflow("SerializedFile output capacity"))?;
            let mut output =
                writer_with_capacity(ByteOrder::Big, capacity, "SerializedFile output buffer")?;

            if format_version < 22 {
                output.write_u32(usize_to_u32(metadata_bytes.len(), "metadata size")?)?;
                output.write_u32(usize_to_u32(file_size, "file size")?)?;
                output.write_u32(format_version)?;
                output.write_u32(usize_to_u32(data_offset, "data offset")?)?;
                output.write_bool(self.byte_order == ByteOrder::Big)?;
                output.write_bytes(&self.header.reserved)?;
            } else {
                output.write_u32(0)?;
                output.write_u32(0)?;
                output.write_u32(format_version)?;
                output.write_u32(0)?;
                output.write_bool(self.byte_order == ByteOrder::Big)?;
                output.write_bytes(&self.header.reserved)?;
                output.write_u32(usize_to_u32(metadata_bytes.len(), "metadata size")?)?;
                output.write_i64(usize_to_i64(file_size, "file size")?)?;
                output.write_i64(usize_to_i64(data_offset, "data offset")?)?;
                output.write_i64(self.unknown)?;
            }

            output.write_bytes(&metadata_bytes)?;
            pad_writer_to(&mut output, data_offset)?;
            write_ordered_object_data(&mut output, &self.objects, object_order.as_deref())?;
            output
        } else {
            let data_offset = 32usize;
            let metadata_size = metadata_bytes
                .len()
                .checked_add(1)
                .ok_or(Error::Overflow("legacy metadata size"))?;
            let file_size = data_offset
                .checked_add(object_data_size)
                .and_then(|size| size.checked_add(metadata_size))
                .ok_or(Error::Overflow("legacy SerializedFile size"))?;
            check_output_limit(file_size, self.limits)?;
            let capacity = file_size
                .checked_add(self.trailing_bytes.len())
                .ok_or(Error::Overflow("SerializedFile output capacity"))?;
            let mut output =
                writer_with_capacity(ByteOrder::Big, capacity, "SerializedFile output buffer")?;

            output.write_u32(usize_to_u32(metadata_size, "metadata size")?)?;
            output.write_u32(usize_to_u32(file_size, "file size")?)?;
            output.write_u32(format_version)?;
            output.write_u32(usize_to_u32(data_offset, "data offset")?)?;
            pad_writer_to(&mut output, data_offset)?;
            write_ordered_object_data(&mut output, &self.objects, object_order.as_deref())?;
            output.write_bool(self.byte_order == ByteOrder::Big)?;
            output.write_bytes(&metadata_bytes)?;
            output
        };

        output.write_bytes(&self.trailing_bytes)?;
        Ok(output.into_inner())
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        self.save()
    }
}
