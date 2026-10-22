//! Serialized type records, shared schemas, and fallback TypeTrees.

use super::{
    Error, Limits, Reader, Result, SerializedFile, SerializedType, TypeTreeNodeInfoHandler,
    UnityString, Writer, read_count, reserve_vec, tpk, typetree, write_len_i32,
};

impl typetree::ReferencedTypeResolver for SerializedFile {
    fn resolve(&self, referenced_type: &typetree::ReferencedType) -> Option<&typetree::Node> {
        self.ref_types.iter().find_map(|serialized_type| {
            let class_matches = serialized_type
                .class_name
                .as_ref()
                .is_some_and(|value| value == &referenced_type.class);
            let namespace_matches = serialized_type
                .namespace
                .as_ref()
                .is_some_and(|value| value == &referenced_type.namespace);
            let assembly_matches = serialized_type
                .assembly_name
                .as_ref()
                .is_some_and(|value| value == &referenced_type.assembly);
            (class_matches && namespace_matches && assembly_matches)
                .then(|| serialized_type.resolved_tree()?.root())
                .flatten()
        })
    }
}
pub(super) fn read_serialized_type(
    reader: &mut Reader<'_>,
    format_version: u32,
    enable_type_tree: bool,
    is_reference_type: bool,
    limits: Limits,
) -> Result<SerializedType> {
    let class_id = reader.read_i32()?;
    let is_stripped_type = (format_version >= 16)
        .then(|| reader.read_bool())
        .transpose()?;
    let script_type_index = if format_version >= 17 {
        reader.read_i16()?
    } else {
        -1
    };

    let mut script_id = None;
    let mut old_type_hash = None;
    if format_version >= 13 {
        let has_script_id = (is_reference_type && script_type_index >= 0)
            || (format_version < 16 && class_id < 0)
            || (format_version >= 16 && class_id == 114);
        if has_script_id {
            script_id = Some(reader.read_bytes_fixed::<16>()?);
        }
        old_type_hash = Some(reader.read_bytes_fixed::<16>()?);
    }

    let mut class_name = None;
    let mut namespace = None;
    let mut assembly_name = None;
    let mut type_dependencies = None;
    let mut node_info_handler = None;
    let tree = if enable_type_tree {
        let tree = if format_version >= 23 {
            let handler = TypeTreeNodeInfoHandler::read(reader, &limits)?;
            let tree = handler
                .info
                .as_ref()
                .map(|info| typetree::clone_tree_with_limits(&info.tree, &limits))
                .transpose()?;
            node_info_handler = Some(handler);
            tree
        } else if format_version >= 12 || format_version == 10 {
            Some(typetree::read_blob(reader, format_version, &limits)?)
        } else {
            Some(typetree::read_old(reader, format_version, &limits)?)
        };

        if format_version >= 21 {
            if is_reference_type {
                class_name = Some(UnityString::new(
                    reader.read_cstring_bytes_limited(limits.max_string_size)?,
                ));
                namespace = Some(UnityString::new(
                    reader.read_cstring_bytes_limited(limits.max_string_size)?,
                ));
                assembly_name = Some(UnityString::new(
                    reader.read_cstring_bytes_limited(limits.max_string_size)?,
                ));
            } else {
                let dependency_count = read_count(
                    reader,
                    "type dependency count",
                    limits.max_collection_len,
                    4,
                )?;
                let mut dependencies = reserve_vec(dependency_count, "type dependencies")?;
                for _ in 0..dependency_count {
                    dependencies.push(reader.read_i32()?);
                }
                type_dependencies = Some(dependencies);
            }
        }
        tree
    } else {
        None
    };

    Ok(SerializedType {
        class_id,
        is_stripped_type,
        script_type_index,
        script_id,
        old_type_hash,
        tree,
        node_info_handler,
        fallback_tree: None,
        class_name,
        namespace,
        assembly_name,
        type_dependencies,
    })
}

pub(super) fn write_serialized_type(
    writer: &mut Writer,
    serialized_type: &SerializedType,
    format_version: u32,
    enable_type_tree: bool,
    is_reference_type: bool,
    limits: Limits,
) -> Result<()> {
    writer.write_i32(serialized_type.class_id)?;
    if format_version >= 16 {
        writer.write_bool(serialized_type.is_stripped_type.ok_or_else(|| {
            Error::parse("format 16+ serialized type is missing is_stripped_type")
        })?)?;
    }
    if format_version >= 17 {
        writer.write_i16(serialized_type.script_type_index)?;
    }

    if format_version >= 13 {
        let has_script_id = (is_reference_type && serialized_type.script_type_index >= 0)
            || (format_version < 16 && serialized_type.class_id < 0)
            || (format_version >= 16 && serialized_type.class_id == 114);
        if has_script_id {
            writer.write_bytes(
                &serialized_type
                    .script_id
                    .ok_or_else(|| Error::parse("serialized type is missing its script ID"))?,
            )?;
        }
        writer.write_bytes(&serialized_type.old_type_hash.ok_or_else(|| {
            Error::parse("format 13+ serialized type is missing its old type hash")
        })?)?;
    }

    if enable_type_tree {
        if format_version >= 23 {
            let handler = serialized_type.node_info_handler.as_ref().ok_or_else(|| {
                Error::parse("format 23+ serialized type is missing its TypeTree record")
            })?;
            if handler.info.is_some() != serialized_type.tree.is_some() {
                return Err(Error::parse(
                    "TypeTree record payload and editable tree disagree about whether a tree is present",
                ));
            }
            handler.write_with_tree(writer, serialized_type.tree.as_ref(), &limits)?;
        } else {
            let tree = serialized_type.tree.as_ref().ok_or_else(|| {
                Error::parse("TypeTree-enabled SerializedFile has a type without an embedded tree")
            })?;
            if format_version >= 12 || format_version == 10 {
                typetree::write_blob(writer, tree, format_version, &limits)?;
            } else {
                typetree::write_old(writer, tree, format_version, &limits)?;
            }
        }

        if format_version >= 21 {
            if is_reference_type {
                writer.write_cstring_bytes(
                    serialized_type
                        .class_name
                        .as_ref()
                        .ok_or_else(|| Error::parse("reference type is missing class name"))?
                        .as_bytes(),
                )?;
                writer.write_cstring_bytes(
                    serialized_type
                        .namespace
                        .as_ref()
                        .ok_or_else(|| Error::parse("reference type is missing namespace"))?
                        .as_bytes(),
                )?;
                writer.write_cstring_bytes(
                    serialized_type
                        .assembly_name
                        .as_ref()
                        .ok_or_else(|| Error::parse("reference type is missing assembly name"))?
                        .as_bytes(),
                )?;
            } else {
                let dependencies = serialized_type.type_dependencies.as_ref().ok_or_else(|| {
                    Error::parse("format 21+ serialized type is missing dependencies")
                })?;
                write_len_i32(writer, dependencies.len(), "type dependency count")?;
                for dependency in dependencies {
                    writer.write_i32(*dependency)?;
                }
            }
        }
    }
    Ok(())
}

pub(super) fn populate_fallback_trees(
    types: &mut [SerializedType],
    unity_version: Option<&str>,
) -> Result<()> {
    let Some(unity_version) = unity_version else {
        return Ok(());
    };
    if unity_version.is_empty() || unity_version == "0.0.0" {
        return Ok(());
    }
    for serialized_type in types.iter_mut().filter(|item| item.tree.is_none()) {
        serialized_type.fallback_tree =
            tpk::lookup_type_tree(serialized_type.class_id, unity_version)?;
    }
    Ok(())
}
