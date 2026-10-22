//! Object metadata and stable payload ordering.

use super::{
    Arc, Error, HashMap, ObjectInfo, Reader, Result, SerializedType, Writer, nonnegative_i64,
    usize_to_i64, usize_to_u32,
};

#[allow(clippy::too_many_arguments)]
pub(super) fn read_object_info(
    reader: &mut Reader<'_>,
    format_version: u32,
    big_id_enabled: bool,
    data_offset: u64,
    types: &[SerializedType],
    legacy_type_indices: Option<&HashMap<i32, i32>>,
    source: Arc<Vec<u8>>,
    source_base: usize,
    declared_file_size: usize,
) -> Result<ObjectInfo> {
    let path_id = if big_id_enabled {
        reader.read_i64()?
    } else if format_version < 14 {
        reader.read_i32()? as i64
    } else {
        reader.align4()?;
        reader.read_i64()?
    };

    let relative_start = if format_version >= 22 {
        nonnegative_i64(reader.read_i64()?, "object byte start")?
    } else {
        reader.read_u32()? as u64
    };
    let byte_start = relative_start
        .checked_add(data_offset)
        .ok_or(Error::Overflow("object byte start"))?;
    let byte_size = reader.read_u32()?;
    let raw_type_id = reader.read_i32()?;

    let (class_id, type_index) = if format_version < 16 {
        let class_id = reader.read_u16()? as i32;
        let type_index = legacy_type_indices
            .and_then(|indices| indices.get(&raw_type_id))
            .copied()
            .unwrap_or(-1);
        (class_id, type_index)
    } else {
        let index = usize::try_from(raw_type_id)
            .map_err(|_| Error::parse(format!("negative serialized type index {raw_type_id}")))?;
        let class_id = types
            .get(index)
            .ok_or_else(|| {
                Error::parse(format!(
                    "serialized type index {index} is outside {} types",
                    types.len()
                ))
            })?
            .class_id;
        (class_id, raw_type_id)
    };

    let is_destroyed = (format_version < 11)
        .then(|| reader.read_u16())
        .transpose()?;
    let script_type_index = ((11..17).contains(&format_version))
        .then(|| reader.read_i16())
        .transpose()?;
    let is_stripped = ((format_version == 15) || (format_version == 16))
        .then(|| reader.read_i8())
        .transpose()?;

    let start = usize::try_from(byte_start).map_err(|_| Error::Overflow("object byte start"))?;
    let size = usize::try_from(byte_size).map_err(|_| Error::Overflow("object byte size"))?;
    let end = start
        .checked_add(size)
        .ok_or(Error::Overflow("object byte range"))?;
    let source_start = source_base
        .checked_add(start)
        .ok_or(Error::Overflow("object source range"))?;
    let source_end = source_base
        .checked_add(end)
        .ok_or(Error::Overflow("object source range"))?;
    if end > declared_file_size || source.get(source_start..source_end).is_none() {
        return Err(Error::parse(format!(
            "object {path_id} range {start}..{end} exceeds file size {declared_file_size}"
        )));
    }

    Ok(ObjectInfo {
        path_id,
        byte_start,
        byte_size,
        type_id: class_id,
        class_id,
        raw_type_id,
        type_index,
        is_destroyed,
        script_type_index,
        is_stripped,
        source,
        source_range: source_start..source_end,
        replacement: None,
    })
}

pub(super) fn write_object_metadata(
    metadata: &mut Writer,
    object: &ObjectInfo,
    format_version: u32,
    big_id_enabled: bool,
    data_position: usize,
) -> Result<()> {
    if big_id_enabled {
        metadata.write_i64(object.path_id)?;
    } else if format_version < 14 {
        metadata.write_i32(
            i32::try_from(object.path_id).map_err(|_| Error::Overflow("object path ID"))?,
        )?;
    } else {
        metadata.align(4)?;
        metadata.write_i64(object.path_id)?;
    }

    let bytes = object.raw_data()?;
    if format_version >= 22 {
        metadata.write_i64(usize_to_i64(data_position, "object data offset")?)?;
    } else {
        metadata.write_u32(usize_to_u32(data_position, "object data offset")?)?;
    }
    metadata.write_u32(usize_to_u32(bytes.len(), "object byte size")?)?;

    metadata.write_i32(object.raw_type_id)?;
    if format_version < 16 {
        metadata.write_u16(
            u16::try_from(object.class_id).map_err(|_| Error::Overflow("object class ID"))?,
        )?;
    }
    if format_version < 11 {
        metadata.write_u16(
            object
                .is_destroyed
                .ok_or_else(|| Error::parse("legacy object is missing is_destroyed"))?,
        )?;
    }
    if (11..17).contains(&format_version) {
        metadata.write_i16(
            object
                .script_type_index
                .ok_or_else(|| Error::parse("object is missing script type index"))?,
        )?;
    }
    if format_version == 15 || format_version == 16 {
        metadata.write_i8(
            object
                .is_stripped
                .ok_or_else(|| Error::parse("object is missing stripped flag"))?,
        )?;
    }
    Ok(())
}
pub(super) fn build_legacy_type_indices(types: &[SerializedType]) -> Result<HashMap<i32, i32>> {
    let mut indices = HashMap::new();
    indices
        .try_reserve(types.len())
        .map_err(|_| Error::Allocation {
            kind: "legacy serialized type index",
            requested: types.len(),
        })?;
    for (index, serialized_type) in types.iter().enumerate() {
        let index = i32::try_from(index).map_err(|_| Error::Overflow("serialized type index"))?;
        indices.entry(serialized_type.class_id).or_insert(index);
    }
    Ok(indices)
}

pub(super) fn build_object_order(objects: &[ObjectInfo]) -> Result<Option<Vec<usize>>> {
    if objects
        .windows(2)
        .all(|pair| matches!(pair, [first, second] if first.path_id <= second.path_id))
    {
        return Ok(None);
    }
    let mut order = Vec::new();
    order
        .try_reserve_exact(objects.len())
        .map_err(|_| Error::Allocation {
            kind: "SerializedFile object order",
            requested: objects.len(),
        })?;
    order.extend(0..objects.len());
    order.sort_unstable_by_key(|index| (objects.get(*index).map(|object| object.path_id), *index));
    Ok(Some(order))
}

pub(super) fn object_in_order<'a>(
    objects: &'a [ObjectInfo],
    order: Option<&[usize]>,
    position: usize,
) -> Result<&'a ObjectInfo> {
    let index = match order {
        Some(order) => *order
            .get(position)
            .ok_or_else(|| Error::parse("SerializedFile object order is incomplete"))?,
        None => position,
    };
    objects
        .get(index)
        .ok_or_else(|| Error::parse("SerializedFile object order contains an invalid index"))
}

pub(super) fn write_ordered_object_data(
    writer: &mut Writer,
    objects: &[ObjectInfo],
    order: Option<&[usize]>,
) -> Result<()> {
    for position in 0..objects.len() {
        let object = object_in_order(objects, order, position)?;
        writer.write_bytes(object.raw_data()?)?;
        writer.align(8)?;
    }
    Ok(())
}
