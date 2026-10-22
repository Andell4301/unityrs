//! Shared schema limits and lossless assembly-name normalization.

use super::MonoScriptIdentity;
use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::typetree::TypeTree;
use crate::value::UnityString;

pub(super) fn normalized_assembly_name(assembly: &UnityString) -> Result<UnityString> {
    if assembly.as_bytes().ends_with(b".dll") {
        return copy_unity_string(assembly.as_bytes(), "MonoScript assembly name");
    }
    let requested = assembly
        .len()
        .checked_add(4)
        .ok_or(Error::Overflow("MonoScript assembly name"))?;
    let mut output = Vec::new();
    output
        .try_reserve_exact(requested)
        .map_err(|_| Error::Allocation {
            kind: "MonoScript assembly name",
            requested,
        })?;
    output.extend_from_slice(assembly.as_bytes());
    output.extend_from_slice(b".dll");
    Ok(UnityString::new(output))
}

pub(super) fn copy_unity_string(bytes: &[u8], kind: &'static str) -> Result<UnityString> {
    let mut output = Vec::new();
    output
        .try_reserve_exact(bytes.len())
        .map_err(|_| Error::Allocation {
            kind,
            requested: bytes.len(),
        })?;
    output.extend_from_slice(bytes);
    Ok(UnityString::new(output))
}

pub(super) fn validate_script_identity(script: &MonoScriptIdentity, limits: &Limits) -> Result<()> {
    for (kind, length) in [
        ("MonoScript assembly name", script.assembly_name.len()),
        ("MonoScript namespace", script.namespace.len()),
        ("MonoScript class name", script.class_name.len()),
    ] {
        if length > limits.max_string_size {
            return Err(Error::limit(kind, length, limits.max_string_size));
        }
    }
    let suffix_length = if script.assembly_name.as_bytes().ends_with(b".dll") {
        0
    } else {
        4
    };
    let normalized_assembly_length = script
        .assembly_name
        .len()
        .checked_add(suffix_length)
        .ok_or(Error::Overflow("MonoScript assembly name"))?;
    if normalized_assembly_length > limits.max_string_size {
        return Err(Error::limit(
            "MonoScript assembly name",
            normalized_assembly_length,
            limits.max_string_size,
        ));
    }
    Ok(())
}

pub(crate) fn validate_tree_limits(tree: &TypeTree, limits: &Limits) -> Result<()> {
    if tree.nodes.len() > limits.max_type_tree_nodes {
        return Err(Error::limit(
            "generated TypeTree node",
            tree.nodes.len(),
            limits.max_type_tree_nodes,
        ));
    }
    let mut stack = Vec::new();
    stack
        .try_reserve_exact(tree.nodes.len())
        .map_err(|_| Error::Allocation {
            kind: "generated TypeTree traversal",
            requested: tree.nodes.len(),
        })?;
    stack.extend(tree.nodes.iter().map(|node| (node, 0usize)));
    let mut count = 0usize;
    while let Some((node, depth)) = stack.pop() {
        count = count
            .checked_add(1)
            .ok_or(Error::Overflow("generated TypeTree node count"))?;
        if count > limits.max_type_tree_nodes {
            return Err(Error::limit(
                "generated TypeTree node",
                count,
                limits.max_type_tree_nodes,
            ));
        }
        if depth > limits.max_type_tree_depth {
            return Err(Error::limit(
                "generated TypeTree depth",
                depth,
                limits.max_type_tree_depth,
            ));
        }
        for (kind, length) in [
            ("generated TypeTree type name", node.type_bytes().len()),
            ("generated TypeTree field name", node.name_bytes().len()),
        ] {
            if length > limits.max_string_size {
                return Err(Error::limit(kind, length, limits.max_string_size));
            }
        }
        if node.children.is_empty() {
            continue;
        }
        let projected = count
            .checked_add(stack.len())
            .and_then(|value| value.checked_add(node.children.len()))
            .ok_or(Error::Overflow("generated TypeTree node count"))?;
        if projected > limits.max_type_tree_nodes {
            return Err(Error::limit(
                "generated TypeTree node",
                projected,
                limits.max_type_tree_nodes,
            ));
        }
        let child_depth = depth
            .checked_add(1)
            .ok_or(Error::Overflow("generated TypeTree depth"))?;
        stack
            .try_reserve(node.children.len())
            .map_err(|_| Error::Allocation {
                kind: "generated TypeTree traversal",
                requested: stack.len().saturating_add(node.children.len()),
            })?;
        stack.extend(node.children.iter().map(|child| (child, child_depth)));
    }
    Ok(())
}
