//! Flat and hierarchical TypeTree traversal.

use super::{Node, SHARED_SUBTREE, TypeTree};
use crate::error::{Error, Result};
use crate::limits::Limits;

pub(super) fn build_tree(flat: Vec<(usize, Node)>) -> Result<TypeTree> {
    let mut roots = Vec::new();
    let mut stack: Vec<Node> = Vec::new();
    let root_count = flat.iter().filter(|(level, _)| *level == 0).count();
    roots
        .try_reserve_exact(root_count)
        .map_err(|_| Error::Allocation {
            kind: "TypeTree roots",
            requested: root_count,
        })?;
    let stack_capacity = flat
        .iter()
        .map(|(level, _)| level.saturating_add(1))
        .max()
        .unwrap_or(0);
    stack
        .try_reserve_exact(stack_capacity)
        .map_err(|_| Error::Allocation {
            kind: "TypeTree hierarchy stack",
            requested: stack_capacity,
        })?;
    for (level, node) in flat {
        while stack.len() > level {
            let completed = stack
                .pop()
                .ok_or_else(|| Error::parse("invalid TypeTree hierarchy"))?;
            if let Some(parent) = stack.last_mut() {
                parent
                    .children
                    .try_reserve(1)
                    .map_err(|_| Error::Allocation {
                        kind: "TypeTree child nodes",
                        requested: parent.children.len().saturating_add(1),
                    })?;
                parent.children.push(completed);
            } else {
                roots.push(completed);
            }
        }
        if stack.len() != level {
            return Err(Error::parse(format!(
                "TypeTree node at level {level} has no parent"
            )));
        }
        stack.push(node);
    }
    while let Some(completed) = stack.pop() {
        if let Some(parent) = stack.last_mut() {
            parent
                .children
                .try_reserve(1)
                .map_err(|_| Error::Allocation {
                    kind: "TypeTree child nodes",
                    requested: parent.children.len().saturating_add(1),
                })?;
            parent.children.push(completed);
        } else {
            roots.push(completed);
        }
    }
    Ok(TypeTree { nodes: roots })
}

pub(super) fn flatten_tree<'a>(
    tree: &'a TypeTree,
    limits: &Limits,
    ignore_shared_children: bool,
) -> Result<Vec<(&'a Node, usize)>> {
    let mut flat = Vec::new();
    let mut stack = Vec::new();
    stack
        .try_reserve_exact(tree.nodes.len())
        .map_err(|_| Error::Allocation {
            kind: "TypeTree traversal stack",
            requested: tree.nodes.len(),
        })?;
    for root in tree.nodes.iter().rev() {
        stack.push((root, 0usize));
    }
    while let Some((node, depth)) = stack.pop() {
        if depth > limits.max_type_tree_depth {
            return Err(Error::limit(
                "TypeTree depth",
                depth,
                limits.max_type_tree_depth,
            ));
        }
        if flat.len() >= limits.max_type_tree_nodes {
            return Err(Error::limit(
                "TypeTree node",
                flat.len().saturating_add(1),
                limits.max_type_tree_nodes,
            ));
        }
        flat.try_reserve(1).map_err(|_| Error::Allocation {
            kind: "flattened TypeTree nodes",
            requested: flat.len().saturating_add(1),
        })?;
        flat.push((node, depth));
        if ignore_shared_children && node.type_flags & SHARED_SUBTREE != 0 {
            continue;
        }
        stack
            .try_reserve(node.children.len())
            .map_err(|_| Error::Allocation {
                kind: "TypeTree traversal stack",
                requested: stack.len().saturating_add(node.children.len()),
            })?;
        for child in node.children.iter().rev() {
            stack.push((child, depth.saturating_add(1)));
        }
    }
    Ok(flat)
}
