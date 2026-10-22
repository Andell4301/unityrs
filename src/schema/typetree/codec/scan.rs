//! Scan object bytes for pointers without constructing dynamic values.

use super::super::util::{check_input_size, require_consumed};
use super::super::{Node, TypeTree};
use super::{CodecOptions, ReferencedType, check_codec_depth, is_vector_node, vector_nodes};
use crate::error::{Error, Result};
use crate::reader::{ByteOrder, Reader};
use crate::reference::PPtr;
use crate::value::UnityString;

/// Scans one complete TypeTree object for canonical `PPtr` values without
/// materializing its dynamic value tree.
///
/// `None` asks the caller to use the regular decoder. This happens when the
/// later dynamic-value traversal would hit one of its own limits; falling back
/// preserves that traversal's exact error ordering and diagnostics.
pub(crate) fn scan_pptrs_with_options(
    data: &[u8],
    byte_order: ByteOrder,
    tree: &TypeTree,
    options: CodecOptions<'_>,
) -> Result<Option<Vec<PPtr>>> {
    check_input_size(data, &options.limits)?;
    if tree.nodes.len() != 1 {
        return Err(Error::parse(format!(
            "object TypeTree has {} root nodes, expected one",
            tree.nodes.len()
        )));
    }
    let root = tree
        .root()
        .ok_or_else(|| Error::parse("empty object TypeTree"))?;
    let mut reader = Reader::new(data, byte_order);
    let mut state = PPtrScanState {
        options,
        pointers: Vec::new(),
        pointer_limit_exceeded: false,
    };
    let scanned = scan_value(&mut reader, root, 0, &mut state, false, true)?;
    if options.require_exact_consumption {
        require_consumed(&reader, "TypeTree object")?;
    }
    if state.pointer_limit_exceeded
        || scanned.stats.count > options.limits.max_array_len
        || scanned.stats.max_depth > options.limits.max_type_tree_depth
    {
        return Ok(None);
    }
    Ok(Some(state.pointers))
}

struct PPtrScanState<'a> {
    options: CodecOptions<'a>,
    pointers: Vec<PPtr>,
    pointer_limit_exceeded: bool,
}

#[derive(Clone, Copy)]
enum ScannedAtom<'data> {
    Other,
    Int(i64),
    UInt(u64),
    String(&'data [u8]),
}

impl ScannedAtom<'_> {
    fn as_i32(self) -> Option<i32> {
        match self {
            Self::Int(value) => i32::try_from(value).ok(),
            Self::UInt(value) => i32::try_from(value).ok(),
            _ => None,
        }
    }

    fn as_i64(self) -> Option<i64> {
        match self {
            Self::Int(value) => Some(value),
            Self::UInt(value) => i64::try_from(value).ok(),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
#[allow(clippy::large_enum_variant)] // Indirection would allocate for every decoded struct.
enum ScannedValue<'data> {
    Atom(ScannedAtom<'data>),
    Struct(ScannedStruct<'data>),
}

#[derive(Clone, Copy, Default)]
struct ScannedStruct<'data> {
    m_file_id: Option<ScannedAtom<'data>>,
    file_id: Option<ScannedAtom<'data>>,
    m_path_id: Option<ScannedAtom<'data>>,
    path_id: Option<ScannedAtom<'data>>,
    class: Option<ScannedAtom<'data>>,
    m_class_name: Option<ScannedAtom<'data>>,
    namespace_short: Option<ScannedAtom<'data>>,
    namespace: Option<ScannedAtom<'data>>,
    m_namespace: Option<ScannedAtom<'data>>,
    assembly_short: Option<ScannedAtom<'data>>,
    assembly: Option<ScannedAtom<'data>>,
    m_assembly_name: Option<ScannedAtom<'data>>,
}

impl<'data> ScannedStruct<'data> {
    fn observe(&mut self, name: &[u8], value: ScannedValue<'data>) {
        let atom = match value {
            ScannedValue::Atom(atom) => atom,
            ScannedValue::Struct(_) => ScannedAtom::Other,
        };
        match name {
            b"m_FileID" => self.m_file_id = Some(atom),
            b"fileID" => self.file_id = Some(atom),
            b"m_PathID" => self.m_path_id = Some(atom),
            b"pathID" => self.path_id = Some(atom),
            b"class" => self.class = Some(atom),
            b"m_ClassName" => self.m_class_name = Some(atom),
            b"ns" => self.namespace_short = Some(atom),
            b"namespace" => self.namespace = Some(atom),
            b"m_NameSpace" => self.m_namespace = Some(atom),
            b"asm" => self.assembly_short = Some(atom),
            b"assembly" => self.assembly = Some(atom),
            b"m_AssemblyName" => self.m_assembly_name = Some(atom),
            _ => {}
        }
    }

    fn pointer(self) -> Option<PPtr> {
        let file_id = self.m_file_id.or(self.file_id)?.as_i32()?;
        let path_id = self.m_path_id.or(self.path_id)?.as_i64()?;
        Some(PPtr::new(file_id, path_id))
    }

    fn string(
        primary: Option<ScannedAtom<'data>>,
        aliases: &[Option<ScannedAtom<'data>>],
    ) -> Option<&'data [u8]> {
        std::iter::once(primary)
            .chain(aliases.iter().copied())
            .flatten()
            .find_map(|value| match value {
                ScannedAtom::String(value) => Some(value),
                _ => None,
            })
    }

    fn class(self) -> Option<&'data [u8]> {
        Self::string(self.class, &[self.m_class_name])
    }

    fn namespace(self) -> Option<&'data [u8]> {
        Self::string(self.namespace_short, &[self.namespace, self.m_namespace])
    }

    fn assembly(self) -> Option<&'data [u8]> {
        Self::string(self.assembly_short, &[self.assembly, self.m_assembly_name])
    }
}

#[derive(Clone, Copy)]
struct ScanStats {
    count: usize,
    max_depth: usize,
}

impl ScanStats {
    const fn one() -> Self {
        Self {
            count: 1,
            max_depth: 0,
        }
    }

    fn include_child(&mut self, child: Self) -> Result<()> {
        self.count = self
            .count
            .checked_add(child.count)
            .ok_or(Error::Overflow("dynamic value count"))?;
        let child_depth = child
            .max_depth
            .checked_add(1)
            .ok_or(Error::Overflow("dynamic value depth"))?;
        self.max_depth = self.max_depth.max(child_depth);
        Ok(())
    }
}

struct Scanned<'data> {
    value: ScannedValue<'data>,
    stats: ScanStats,
}

impl<'data> Scanned<'data> {
    fn atom(value: ScannedAtom<'data>) -> Self {
        Self {
            value: ScannedValue::Atom(value),
            stats: ScanStats::one(),
        }
    }
}

fn scan_value<'data>(
    reader: &mut Reader<'data>,
    node: &Node,
    depth: usize,
    state: &mut PPtrScanState<'_>,
    has_managed_registry: bool,
    apply_node_alignment: bool,
) -> Result<Scanned<'data>> {
    check_codec_depth(depth, &state.options.limits)?;
    let node_type = std::str::from_utf8(node.type_bytes()).unwrap_or("");
    let mut array_alignment = false;
    let scanned = match node_type {
        "SInt8" => Scanned::atom(ScannedAtom::Int(i64::from(reader.read_i8()?))),
        "UInt8" | "char" => Scanned::atom(ScannedAtom::UInt(u64::from(reader.read_u8()?))),
        "short" | "SInt16" => Scanned::atom(ScannedAtom::Int(i64::from(reader.read_i16()?))),
        "unsigned short" | "UInt16" => {
            Scanned::atom(ScannedAtom::UInt(u64::from(reader.read_u16()?)))
        }
        "int" | "SInt32" => Scanned::atom(ScannedAtom::Int(i64::from(reader.read_i32()?))),
        "unsigned int" | "UInt32" | "Type*" => {
            Scanned::atom(ScannedAtom::UInt(u64::from(reader.read_u32()?)))
        }
        "long long" | "SInt64" => Scanned::atom(ScannedAtom::Int(reader.read_i64()?)),
        "unsigned long long" | "UInt64" | "FileSize" => {
            Scanned::atom(ScannedAtom::UInt(reader.read_u64()?))
        }
        "float" => {
            reader.read_f32()?;
            Scanned::atom(ScannedAtom::Other)
        }
        "double" => {
            reader.read_f64()?;
            Scanned::atom(ScannedAtom::Other)
        }
        "bool" => {
            reader.read_bool()?;
            Scanned::atom(ScannedAtom::Other)
        }
        "string" => Scanned::atom(ScannedAtom::String(scan_aligned_unity_string(
            reader,
            state.options.limits.max_string_size,
        )?)),
        "TypelessData" => {
            let length = reader.read_count("TypelessData", state.options.limits.max_array_len)?;
            reader.read_slice(length)?;
            Scanned::atom(ScannedAtom::Other)
        }
        "pair" => scan_pair(reader, node, depth, state, has_managed_registry)?,
        "ReferencedObject" => {
            scan_referenced_object(reader, node, depth, state, has_managed_registry)?
        }
        _ if is_vector_node(node) => {
            let (value, needs_alignment) =
                scan_vector(reader, node, depth, state, has_managed_registry)?;
            array_alignment = needs_alignment;
            value
        }
        _ if !node.children.is_empty() => {
            scan_struct(reader, node, depth, state, has_managed_registry)?
        }
        _ if node.byte_size > 0 => {
            let length = usize::try_from(node.byte_size)
                .map_err(|_| Error::Overflow("unknown TypeTree leaf size"))?;
            if length > state.options.limits.max_array_len {
                return Err(Error::limit(
                    "unknown TypeTree leaf",
                    length,
                    state.options.limits.max_array_len,
                ));
            }
            reader.read_slice(length)?;
            Scanned::atom(ScannedAtom::Other)
        }
        _ if node.byte_size == 0 => Scanned::atom(ScannedAtom::Other),
        _ => {
            return Err(Error::unsupported(format!(
                "cannot determine encoded size of TypeTree leaf '{}'",
                node.type_name
            )));
        }
    };

    if (apply_node_alignment && node.is_aligned()) || array_alignment {
        reader.align4()?;
    }
    Ok(scanned)
}

fn push_scanned_pointer(state: &mut PPtrScanState<'_>, pointer: PPtr) -> Result<()> {
    if state.pointers.len() >= state.options.limits.max_array_len {
        state.pointer_limit_exceeded = true;
        return Ok(());
    }
    state
        .pointers
        .try_reserve(1)
        .map_err(|_| Error::Allocation {
            kind: "dynamic pointer result",
            requested: state.pointers.len().saturating_add(1),
        })?;
    state.pointers.push(pointer);
    Ok(())
}

fn finish_scanned_struct<'data>(
    state: &mut PPtrScanState<'_>,
    pointer_start: usize,
    summary: ScannedStruct<'data>,
    stats: ScanStats,
) -> Result<Scanned<'data>> {
    let stats = if let Some(pointer) = summary.pointer() {
        state.pointers.truncate(pointer_start);
        push_scanned_pointer(state, pointer)?;
        ScanStats::one()
    } else {
        stats
    };
    Ok(Scanned {
        value: ScannedValue::Struct(summary),
        stats,
    })
}

fn scan_pair<'data>(
    reader: &mut Reader<'data>,
    node: &Node,
    depth: usize,
    state: &mut PPtrScanState<'_>,
    has_managed_registry: bool,
) -> Result<Scanned<'data>> {
    let (first, second) = scan_pair_parts(reader, node, depth, state, has_managed_registry)?;
    let mut stats = ScanStats::one();
    stats.include_child(first.stats)?;
    stats.include_child(second.stats)?;
    Ok(Scanned {
        value: ScannedValue::Atom(ScannedAtom::Other),
        stats,
    })
}

fn scan_pair_parts<'data>(
    reader: &mut Reader<'data>,
    node: &Node,
    depth: usize,
    state: &mut PPtrScanState<'_>,
    has_managed_registry: bool,
) -> Result<(Scanned<'data>, Scanned<'data>)> {
    check_codec_depth(depth, &state.options.limits)?;
    let [first_node, second_node] = node.children.as_slice() else {
        return Err(Error::parse(format!(
            "pair node has {} children, expected two",
            node.children.len()
        )));
    };
    let first = scan_value(
        reader,
        first_node,
        depth.saturating_add(1),
        state,
        has_managed_registry,
        true,
    )?;
    let second = scan_value(
        reader,
        second_node,
        depth.saturating_add(1),
        state,
        has_managed_registry,
        true,
    )?;
    Ok((first, second))
}

fn scan_struct<'data>(
    reader: &mut Reader<'data>,
    node: &Node,
    depth: usize,
    state: &mut PPtrScanState<'_>,
    has_managed_registry: bool,
) -> Result<Scanned<'data>> {
    if node.children.len() > state.options.limits.max_collection_len {
        return Err(Error::limit(
            "TypeTree struct field",
            node.children.len(),
            state.options.limits.max_collection_len,
        ));
    }
    let pointer_start = state.pointers.len();
    let mut summary = ScannedStruct::default();
    let mut stats = ScanStats::one();
    let mut has_managed_registry = has_managed_registry;
    for child in &node.children {
        if child.type_is("ManagedReferencesRegistry") {
            if has_managed_registry {
                continue;
            }
            has_managed_registry = true;
        }
        let scanned = scan_value(
            reader,
            child,
            depth.saturating_add(1),
            state,
            has_managed_registry,
            true,
        )?;
        stats.include_child(scanned.stats)?;
        summary.observe(child.name_bytes(), scanned.value);
    }
    finish_scanned_struct(state, pointer_start, summary, stats)
}

#[derive(Clone, Copy)]
#[allow(clippy::large_enum_variant)] // Managed descriptors are uncommon; keep scanning heap-free.
enum ScannedTypeContainer<'data> {
    Missing,
    Invalid,
    Struct(ScannedStruct<'data>),
}

fn scan_referenced_object<'data>(
    reader: &mut Reader<'data>,
    node: &Node,
    depth: usize,
    state: &mut PPtrScanState<'_>,
    has_managed_registry: bool,
) -> Result<Scanned<'data>> {
    if node.children.len() > state.options.limits.max_collection_len {
        return Err(Error::limit(
            "ReferencedObject field",
            node.children.len(),
            state.options.limits.max_collection_len,
        ));
    }
    let pointer_start = state.pointers.len();
    let mut summary = ScannedStruct::default();
    let mut stats = ScanStats::one();
    let mut type_container = ScannedTypeContainer::Missing;
    for child in &node.children {
        let scanned = if child.type_is("ReferencedObjectData") {
            let referenced_type = scanned_referenced_type(type_container)?;
            if referenced_type.class.is_empty() {
                Scanned::atom(ScannedAtom::Other)
            } else if let Some(resolved) = state
                .options
                .referenced_types
                .and_then(|resolver| resolver.resolve(&referenced_type))
            {
                scan_value(
                    reader,
                    resolved,
                    depth.saturating_add(1),
                    state,
                    has_managed_registry,
                    true,
                )?
            } else if !child.children.is_empty() {
                scan_value(
                    reader,
                    child,
                    depth.saturating_add(1),
                    state,
                    has_managed_registry,
                    true,
                )?
            } else {
                return Err(Error::unsupported(format!(
                    "no TypeTree for managed reference '{}:{}:{}'",
                    referenced_type.assembly, referenced_type.namespace, referenced_type.class
                )));
            }
        } else {
            scan_value(
                reader,
                child,
                depth.saturating_add(1),
                state,
                has_managed_registry,
                true,
            )?
        };
        stats.include_child(scanned.stats)?;
        if child.name_is("type") || child.name_is("m_Type") {
            type_container = match scanned.value {
                ScannedValue::Struct(value) => ScannedTypeContainer::Struct(value),
                ScannedValue::Atom(_) => ScannedTypeContainer::Invalid,
            };
        }
        summary.observe(child.name_bytes(), scanned.value);
    }
    finish_scanned_struct(state, pointer_start, summary, stats)
}

fn scanned_referenced_type(container: ScannedTypeContainer<'_>) -> Result<ReferencedType> {
    let summary = match container {
        ScannedTypeContainer::Missing => {
            return Err(Error::parse(
                "ReferencedObjectData appeared before its type descriptor",
            ));
        }
        ScannedTypeContainer::Invalid => ScannedStruct::default(),
        ScannedTypeContainer::Struct(summary) => summary,
    };
    let class = summary
        .class()
        .ok_or_else(|| Error::parse("managed reference type has no class field"))?;
    Ok(ReferencedType {
        class: UnityString::from_bytes(class),
        namespace: UnityString::from_bytes(summary.namespace().unwrap_or_default()),
        assembly: UnityString::from_bytes(summary.assembly().unwrap_or_default()),
    })
}

fn scan_vector<'data>(
    reader: &mut Reader<'data>,
    node: &Node,
    depth: usize,
    state: &mut PPtrScanState<'_>,
    has_managed_registry: bool,
) -> Result<(Scanned<'data>, bool)> {
    let (array_node, data_node) = vector_nodes(node)?;
    let length = reader.read_count("TypeTree array", state.options.limits.max_array_len)?;
    let suppress_element_alignment = data_node.is_aligned();
    let mut stats = ScanStats::one();

    if data_node.type_is("UInt8") || data_node.type_is("char") {
        reader.read_slice(length)?;
    } else if data_node.type_is("pair") {
        for _ in 0..length {
            let (first, second) = scan_pair_parts(
                reader,
                data_node,
                depth.saturating_add(1),
                state,
                has_managed_registry,
            )?;
            stats.include_child(first.stats)?;
            stats.include_child(second.stats)?;
        }
    } else {
        for _ in 0..length {
            let value = scan_value(
                reader,
                data_node,
                depth.saturating_add(1),
                state,
                has_managed_registry,
                !suppress_element_alignment,
            )?;
            stats.include_child(value.stats)?;
        }
    }
    if suppress_element_alignment {
        reader.align4()?;
    }
    Ok((
        Scanned {
            value: ScannedValue::Atom(ScannedAtom::Other),
            stats,
        },
        array_node.is_aligned(),
    ))
}

fn scan_aligned_unity_string<'data>(
    reader: &mut Reader<'data>,
    max_size: usize,
) -> Result<&'data [u8]> {
    let length = reader.read_count("string", max_size)?;
    let bytes = reader.read_slice(length)?;
    reader.align4()?;
    Ok(bytes)
}

#[cfg(test)]
mod tests;
