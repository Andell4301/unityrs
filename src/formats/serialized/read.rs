//! SerializedFile headers, metadata, and object-table parsing.

use super::{
    Arc, BuildTarget, ByteOrder, Error, HashMap, Limits, MAX_FORMAT_VERSION, MIN_FORMAT_VERSION,
    Range, Reader, Result, SerializedFile, SerializedFileHeader, TypeTreeNodeInfoHandler,
    UnityString, UnityVersion, build_legacy_type_indices, copy_bytes, nonnegative_i64,
    populate_fallback_trees, read_count, read_external, read_object_info, read_script_type,
    read_serialized_type, reserve_vec, typetree,
};

pub(super) fn parse_serialized(data: Vec<u8>, limits: Limits) -> Result<SerializedFile> {
    let source = Arc::new(data);
    let source_range = 0..source.len();
    parse_serialized_source(source, source_range, limits)
}

pub(super) fn parse_serialized_source(
    source: Arc<Vec<u8>>,
    source_range: Range<usize>,
    limits: Limits,
) -> Result<SerializedFile> {
    let source_base = source_range.start;
    let input = source
        .get(source_range.clone())
        .ok_or_else(|| Error::parse("invalid SerializedFile source range"))?;
    let mut header_reader = Reader::new(input, ByteOrder::Big);
    let metadata_size_old = header_reader.read_u32()?;
    let file_size_old = header_reader.read_u32()? as u64;
    let format_version = header_reader.read_u32()?;
    let data_offset_old = header_reader.read_u32()? as u64;

    if !(MIN_FORMAT_VERSION..=MAX_FORMAT_VERSION).contains(&format_version) {
        return Err(Error::unsupported(format!(
            "SerializedFile format version {format_version}"
        )));
    }

    let mut reserved = [0; 3];
    let mut unknown = 0i64;
    let (metadata_size, file_size, data_offset, byte_order, metadata_start, metadata_end) =
        if format_version >= 9 {
            let endian_byte = header_reader.read_u8()?;
            reserved = header_reader.read_bytes_fixed::<3>()?;
            let (metadata_size, file_size, data_offset) = if format_version >= 22 {
                let metadata_size = header_reader.read_u32()?;
                let file_size = nonnegative_i64(header_reader.read_i64()?, "file size")?;
                let data_offset = nonnegative_i64(header_reader.read_i64()?, "data offset")?;
                unknown = header_reader.read_i64()?;
                (metadata_size, file_size, data_offset)
            } else {
                (metadata_size_old, file_size_old, data_offset_old)
            };
            let metadata_start = usize::try_from(header_reader.pos())
                .map_err(|_| Error::Overflow("metadata start"))?;
            let metadata_end = metadata_start
                .checked_add(metadata_size as usize)
                .ok_or(Error::Overflow("metadata range"))?;
            (
                metadata_size,
                file_size,
                data_offset,
                if endian_byte == 0 {
                    ByteOrder::Little
                } else {
                    ByteOrder::Big
                },
                metadata_start,
                metadata_end,
            )
        } else {
            let file_size = file_size_old;
            let metadata_size = metadata_size_old;
            let metadata_with_endian = file_size
                .checked_sub(metadata_size as u64)
                .ok_or_else(|| Error::parse("legacy metadata starts before the file"))?;
            let metadata_with_endian = usize::try_from(metadata_with_endian)
                .map_err(|_| Error::Overflow("legacy metadata start"))?;
            let endian_byte = *input.get(metadata_with_endian).ok_or_else(|| {
                Error::parse("legacy SerializedFile endian byte is outside the input")
            })?;
            let metadata_start = metadata_with_endian
                .checked_add(1)
                .ok_or(Error::Overflow("legacy metadata start"))?;
            let metadata_end =
                usize::try_from(file_size).map_err(|_| Error::Overflow("legacy metadata end"))?;
            (
                metadata_size,
                file_size,
                data_offset_old,
                if endian_byte == 0 {
                    ByteOrder::Little
                } else {
                    ByteOrder::Big
                },
                metadata_start,
                metadata_end,
            )
        };

    let declared_file_size =
        usize::try_from(file_size).map_err(|_| Error::Overflow("file size"))?;
    if declared_file_size > input.len() {
        return Err(Error::parse(format!(
            "SerializedFile declares {declared_file_size} bytes but input has {}",
            input.len()
        )));
    }
    if metadata_end > declared_file_size || metadata_start > metadata_end {
        return Err(Error::parse(format!(
            "invalid SerializedFile metadata range {metadata_start}..{metadata_end} for file size {declared_file_size}"
        )));
    }
    let data_offset_usize =
        usize::try_from(data_offset).map_err(|_| Error::Overflow("data offset"))?;
    if data_offset_usize > declared_file_size {
        return Err(Error::parse(format!(
            "SerializedFile data offset {data_offset_usize} exceeds file size {declared_file_size}"
        )));
    }
    if format_version >= 9 && metadata_end > data_offset_usize {
        return Err(Error::parse(format!(
            "SerializedFile metadata ends at {metadata_end}, after data offset {data_offset_usize}"
        )));
    }

    let metadata_bytes = input
        .get(metadata_start..metadata_end)
        .ok_or_else(|| Error::parse("invalid SerializedFile metadata range"))?;
    let mut reader = Reader::new(metadata_bytes, byte_order);

    let unity_version = if format_version >= 7 {
        UnityString::new(reader.read_cstring_bytes_limited(limits.max_string_size)?)
    } else {
        UnityString::default()
    };
    let parsed_unity_version = unity_version
        .as_str()
        .and_then(|version| UnityVersion::parse(version).ok());
    let target_platform = if format_version >= 8 {
        BuildTarget(reader.read_i32()?)
    } else {
        BuildTarget(0)
    };
    let enable_type_tree = if format_version >= 13 {
        reader.read_bool()?
    } else {
        true
    };

    let type_count = read_count(
        &mut reader,
        "serialized type count",
        limits.max_collection_len,
        4,
    )?;
    let mut types = reserve_vec(type_count, "serialized types")?;
    for _ in 0..type_count {
        types.push(read_serialized_type(
            &mut reader,
            format_version,
            enable_type_tree,
            false,
            limits,
        )?);
    }
    populate_fallback_trees(&mut types, unity_version.as_str())?;
    let legacy_type_indices = if format_version < 16 {
        Some(build_legacy_type_indices(&types)?)
    } else {
        None
    };

    let big_id_enabled = if (7..14).contains(&format_version) {
        reader.read_i32()? != 0
    } else {
        false
    };

    let minimum_object_size = if format_version >= 22 { 24 } else { 16 };
    let object_count = read_count(
        &mut reader,
        "object count",
        limits.max_collection_len,
        minimum_object_size,
    )?;
    let mut objects = reserve_vec(object_count, "objects")?;
    for _ in 0..object_count {
        objects.push(read_object_info(
            &mut reader,
            format_version,
            big_id_enabled,
            data_offset,
            &types,
            legacy_type_indices.as_ref(),
            Arc::clone(&source),
            source_base,
            declared_file_size,
        )?);
    }

    let script_types = if format_version >= 11 {
        let script_count = read_count(
            &mut reader,
            "script type count",
            limits.max_collection_len,
            8,
        )?;
        let mut scripts = reserve_vec(script_count, "script types")?;
        for _ in 0..script_count {
            scripts.push(read_script_type(&mut reader, format_version)?);
        }
        scripts
    } else {
        Vec::new()
    };

    let external_count = read_count(&mut reader, "external count", limits.max_collection_len, 1)?;
    let mut externals = reserve_vec(external_count, "externals")?;
    for _ in 0..external_count {
        externals.push(read_external(&mut reader, format_version, limits)?);
    }

    let mut ref_types = if format_version >= 20 {
        let ref_count = read_count(
            &mut reader,
            "reference type count",
            limits.max_collection_len,
            4,
        )?;
        let mut refs = reserve_vec(ref_count, "reference types")?;
        for _ in 0..ref_count {
            refs.push(read_serialized_type(
                &mut reader,
                format_version,
                enable_type_tree,
                true,
                limits,
            )?);
        }
        refs
    } else {
        Vec::new()
    };

    let shared_subtrees = if format_version >= 26 {
        let count = read_count(
            &mut reader,
            "shared subtree count",
            limits.max_collection_len,
            20,
        )?;
        let mut subtrees = reserve_vec(count, "shared TypeTrees")?;
        for _ in 0..count {
            subtrees.push(TypeTreeNodeInfoHandler::read(&mut reader, &limits)?);
        }
        let mut by_hash = HashMap::new();
        by_hash.try_reserve(count).map_err(|_| Error::Allocation {
            kind: "shared TypeTree index",
            requested: count,
        })?;
        for subtree in &subtrees {
            if by_hash.insert(subtree.hash, subtree).is_some() {
                return Err(Error::parse("duplicate shared TypeTree hash"));
            }
        }
        for serialized_type in types.iter_mut().chain(ref_types.iter_mut()) {
            if let Some(info) = serialized_type
                .node_info_handler
                .as_ref()
                .and_then(|handler| handler.info.as_ref())
            {
                serialized_type.tree = Some(typetree::resolve_shared_tree(
                    &info.tree,
                    &info.ref_hashes,
                    &by_hash,
                    &limits,
                )?);
            }
        }
        subtrees
    } else {
        Vec::new()
    };

    let user_information = if format_version >= 5 {
        Some(UnityString::new(
            reader.read_cstring_bytes_limited(limits.max_string_size)?,
        ))
    } else {
        None
    };
    let metadata_tail = reader.read_bytes(reader.remaining())?;
    let trailing_bytes = copy_bytes(
        input
            .get(declared_file_size..)
            .ok_or_else(|| Error::parse("invalid trailing byte range"))?,
        "SerializedFile trailing bytes",
    )?;

    Ok(SerializedFile {
        header: SerializedFileHeader {
            metadata_size,
            file_size,
            format_version,
            data_offset,
            byte_order,
            reserved,
        },
        version: format_version,
        byte_order,
        data_offset,
        target_platform,
        unity_version,
        parsed_unity_version,
        enable_type_tree,
        types,
        objects,
        script_types,
        externals,
        ref_types,
        shared_subtrees,
        user_information,
        unknown,
        big_id_enabled,
        metadata_tail,
        trailing_bytes,
        is_dependency: false,
        metadata_changed: false,
        source,
        source_range,
        limits,
    })
}
