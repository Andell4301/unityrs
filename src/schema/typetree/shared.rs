//! Bounded cloning and expansion of shared TypeTree subtrees.

use super::util::try_clone_string;
use super::{MAX_CODEC_RECURSION_DEPTH, Node, SHARED_SUBTREE, TypeTree, TypeTreeNodeInfoHandler};
use crate::error::{Error, Result};
use crate::limits::{Limits, copy_bytes};
use std::collections::HashMap;

pub(crate) fn clone_tree_with_limits(tree: &TypeTree, limits: &Limits) -> Result<TypeTree> {
    let mut state = TreeExpansion {
        shared: None,
        active: Vec::new(),
        nodes: 0,
        limits,
    };
    Ok(TypeTree {
        nodes: state.children(&tree.nodes, &[], 0)?,
    })
}

pub(crate) fn resolve_shared_tree(
    tree: &TypeTree,
    hashes: &[[u8; 16]],
    shared: &HashMap<[u8; 16], &TypeTreeNodeInfoHandler>,
    limits: &Limits,
) -> Result<TypeTree> {
    let mut state = TreeExpansion {
        shared: Some(shared),
        active: Vec::new(),
        nodes: 0,
        limits,
    };
    Ok(TypeTree {
        nodes: state.children(&tree.nodes, hashes, 0)?,
    })
}

struct TreeExpansion<'a> {
    shared: Option<&'a HashMap<[u8; 16], &'a TypeTreeNodeInfoHandler>>,
    active: Vec<[u8; 16]>,
    nodes: usize,
    limits: &'a Limits,
}

impl TreeExpansion<'_> {
    fn check_depth(&self, depth: usize) -> Result<()> {
        if depth > self.limits.max_type_tree_depth {
            return Err(Error::limit(
                "shared TypeTree depth",
                depth,
                self.limits.max_type_tree_depth,
            ));
        }
        // Alias roots do not add levels to the expanded tree, but still use
        // stack frames while resolving. Bound that separately from tree depth.
        let stack_depth = depth
            .checked_add(self.active.len())
            .ok_or(Error::Overflow("shared TypeTree recursion"))?;
        if stack_depth > MAX_CODEC_RECURSION_DEPTH {
            return Err(Error::limit(
                "shared TypeTree recursion",
                stack_depth,
                MAX_CODEC_RECURSION_DEPTH,
            ));
        }
        Ok(())
    }

    fn children(&mut self, nodes: &[Node], hashes: &[[u8; 16]], depth: usize) -> Result<Vec<Node>> {
        self.check_depth(depth)?;
        let minimum_count = self
            .nodes
            .checked_add(nodes.len())
            .ok_or(Error::Overflow("expanded TypeTree nodes"))?;
        if minimum_count > self.limits.max_type_tree_nodes {
            return Err(Error::limit(
                "expanded TypeTree nodes",
                minimum_count,
                self.limits.max_type_tree_nodes,
            ));
        }
        let mut result = Vec::new();
        result
            .try_reserve_exact(nodes.len())
            .map_err(|_| Error::Allocation {
                kind: "expanded TypeTree nodes",
                requested: nodes.len(),
            })?;
        for node in nodes {
            self.nodes = self
                .nodes
                .checked_add(1)
                .ok_or(Error::Overflow("expanded TypeTree nodes"))?;
            if self.nodes > self.limits.max_type_tree_nodes {
                return Err(Error::limit(
                    "expanded TypeTree nodes",
                    self.nodes,
                    self.limits.max_type_tree_nodes,
                ));
            }
            let children = if self.shared.is_some() && node.type_flags & SHARED_SUBTREE != 0 {
                self.shared_children(node, hashes, depth)?
            } else if node.children.is_empty() {
                Vec::new()
            } else {
                self.children(
                    &node.children,
                    hashes,
                    depth
                        .checked_add(1)
                        .ok_or(Error::Overflow("TypeTree depth"))?,
                )?
            };
            result.push(Node {
                type_name: try_clone_string(&node.type_name, "TypeTree type name")?,
                name: try_clone_string(&node.name, "TypeTree node name")?,
                byte_size: node.byte_size,
                meta_flags: node.meta_flags,
                children,
                level: depth,
                version: node.version,
                type_flags: node.type_flags,
                variable_count: node.variable_count,
                index: node.index,
                meta_flags_present: node.meta_flags_present,
                ref_type_hash: node.ref_type_hash,
                type_name_bytes: node
                    .type_name_bytes
                    .as_deref()
                    .map(|bytes| copy_bytes(bytes, "TypeTree type bytes"))
                    .transpose()?,
                name_bytes: node
                    .name_bytes
                    .as_deref()
                    .map(|bytes| copy_bytes(bytes, "TypeTree name bytes"))
                    .transpose()?,
                type_string_offset: node.type_string_offset,
                name_string_offset: node.name_string_offset,
            });
        }
        Ok(result)
    }

    fn shared_children(
        &mut self,
        node: &Node,
        hashes: &[[u8; 16]],
        depth: usize,
    ) -> Result<Vec<Node>> {
        let index = node
            .ref_type_hash
            .ok_or_else(|| Error::parse("shared TypeTree node has no reference index"))?;
        let index = usize::try_from(index)
            .map_err(|_| Error::Overflow("shared TypeTree reference index"))?;
        let hash = *hashes.get(index).ok_or_else(|| {
            Error::parse(format!(
                "shared TypeTree reference index {index} is out of range"
            ))
        })?;
        if self.active.contains(&hash) {
            return Err(Error::parse("cyclic shared TypeTree reference"));
        }
        let handler = self
            .shared
            .and_then(|shared| shared.get(&hash))
            .copied()
            .ok_or_else(|| Error::parse("shared TypeTree reference hash is missing"))?;
        let Some(info) = &handler.info else {
            return Ok(Vec::new());
        };
        let [root] = info.tree.nodes.as_slice() else {
            return Err(Error::parse(
                "shared TypeTree requires exactly one root node",
            ));
        };
        self.active.try_reserve(1).map_err(|_| Error::Allocation {
            kind: "shared TypeTree reference stack",
            requested: self.active.len().saturating_add(1),
        })?;
        self.active.push(hash);
        self.check_depth(depth)?;
        let result = if root.type_flags & SHARED_SUBTREE != 0 {
            self.shared_children(root, &info.ref_hashes, depth)
        } else if root.children.is_empty() {
            Ok(Vec::new())
        } else {
            self.children(
                &root.children,
                &info.ref_hashes,
                depth
                    .checked_add(1)
                    .ok_or(Error::Overflow("TypeTree depth"))?,
            )
        };
        self.active.pop();
        result
    }
}
