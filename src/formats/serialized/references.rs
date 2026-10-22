//! Script and external-file reference records.

use super::{
    Error, FileIdentifier, Limits, LocalSerializedObjectIdentifier, Reader, Result, UnityString,
    Writer,
};

pub(super) fn read_script_type(
    reader: &mut Reader<'_>,
    format_version: u32,
) -> Result<LocalSerializedObjectIdentifier> {
    let local_serialized_file_index = reader.read_i32()?;
    let local_identifier_in_file = if format_version < 14 {
        reader.read_i32()? as i64
    } else {
        reader.align4()?;
        reader.read_i64()?
    };
    Ok(LocalSerializedObjectIdentifier {
        local_serialized_file_index,
        local_identifier_in_file,
    })
}

pub(super) fn write_script_type(
    writer: &mut Writer,
    script_type: &LocalSerializedObjectIdentifier,
    format_version: u32,
) -> Result<()> {
    writer.write_i32(script_type.local_serialized_file_index)?;
    if format_version < 14 {
        writer.write_i32(
            i32::try_from(script_type.local_identifier_in_file)
                .map_err(|_| Error::Overflow("local script identifier"))?,
        )
    } else {
        writer.align(4)?;
        writer.write_i64(script_type.local_identifier_in_file)
    }
}

pub(super) fn read_external(
    reader: &mut Reader<'_>,
    format_version: u32,
    limits: Limits,
) -> Result<FileIdentifier> {
    let temp_empty = if format_version >= 6 {
        Some(UnityString::new(
            reader.read_cstring_bytes_limited(limits.max_string_size)?,
        ))
    } else {
        None
    };
    let (guid, kind) = if format_version >= 5 {
        (
            Some(reader.read_bytes_fixed::<16>()?),
            Some(reader.read_i32()?),
        )
    } else {
        (None, None)
    };
    let path = UnityString::new(reader.read_cstring_bytes_limited(limits.max_string_size)?);
    Ok(FileIdentifier {
        temp_empty,
        guid,
        kind,
        path,
    })
}

pub(super) fn write_external(
    writer: &mut Writer,
    external: &FileIdentifier,
    format_version: u32,
) -> Result<()> {
    if format_version >= 6 {
        writer.write_cstring_bytes(
            external
                .temp_empty
                .as_ref()
                .ok_or_else(|| Error::parse("external is missing its temporary path"))?
                .as_bytes(),
        )?;
    }
    if format_version >= 5 {
        writer.write_bytes(
            &external
                .guid
                .ok_or_else(|| Error::parse("external is missing its GUID"))?,
        )?;
        writer.write_i32(
            external
                .kind
                .ok_or_else(|| Error::parse("external is missing its type"))?,
        )?;
    }
    writer.write_cstring_bytes(external.path.as_bytes())
}
