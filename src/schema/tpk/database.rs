//! Version selection and construction of TypeTrees from TPK records.

use super::TypeTreeDatabase;
use super::records::{TpkClassInformation, TpkCommonStrings, TpkUnityNode, select_version};
use super::util::{
    checked_mul, ensure_minimum_bytes, read_count, read_var_string, try_clone_string, try_reserve,
};
use crate::error::{Error, Result};
use crate::limits::Limits;
use crate::reader::{ByteOrder, Reader};
use crate::typetree::{Node, TypeTree};
use std::collections::HashMap;

impl TypeTreeDatabase {
    pub(super) fn from_payload(data: &[u8], tpk_version: u8, limits: &Limits) -> Result<Self> {
        let mut r = Reader::new(data, ByteOrder::Little);

        let _creation_time = r.read_i64()?;

        let version_count = read_count(&mut r, "TPK version count", limits.max_collection_len)?;
        ensure_minimum_bytes(&r, version_count, 8, "TPK versions")?;
        r.skip(checked_mul(version_count, 8, "TPK version bytes")?)?;

        let class_count = read_count(&mut r, "TPK class count", limits.max_collection_len)?;
        ensure_minimum_bytes(&r, class_count, 8, "TPK classes")?;
        let mut classes = Vec::new();
        try_reserve(&mut classes, class_count, "TPK classes")?;
        for _ in 0..class_count {
            classes.push(TpkClassInformation::read(&mut r, limits)?);
        }
        let mut class_indices = HashMap::new();
        class_indices
            .try_reserve(classes.len())
            .map_err(|_| Error::Allocation {
                kind: "TPK class index",
                requested: classes.len(),
            })?;
        for (index, class) in classes.iter().enumerate() {
            class_indices.entry(class.id).or_insert(index);
        }

        let common_strings = TpkCommonStrings::read(&mut r, tpk_version, limits)?;

        let node_count = read_count(&mut r, "TPK node count", limits.max_type_tree_nodes)?;
        ensure_minimum_bytes(&r, node_count, 17, "TPK nodes")?;
        let mut nodes = Vec::new();
        try_reserve(&mut nodes, node_count, "TPK nodes")?;
        for _ in 0..node_count {
            nodes.push(TpkUnityNode::read(&mut r, limits)?);
        }

        let string_count = read_count(&mut r, "TPK string count", limits.max_collection_len)?;
        ensure_minimum_bytes(&r, string_count, 1, "TPK strings")?;
        let mut strings = Vec::new();
        try_reserve(&mut strings, string_count, "TPK strings")?;
        for _ in 0..string_count {
            strings.push(read_var_string(&mut r, limits)?);
        }
        let latest_common_strings = common_strings.latest_lookup(&strings)?;

        Ok(Self {
            classes,
            class_indices,
            common_strings,
            latest_common_strings,
            nodes,
            strings,
            limits: *limits,
        })
    }

    pub(super) fn lookup_type_tree_packed(
        &self,
        class_id: i32,
        version: u64,
    ) -> Result<Option<TypeTree>> {
        let Some(class_info) = self
            .class_indices
            .get(&class_id)
            .and_then(|index| self.classes.get(*index))
        else {
            return Ok(None);
        };
        let Some(class) = class_info.for_version(version) else {
            return Ok(None);
        };
        let root = class.release_root_node.or(class.editor_root_node);
        let Some(root_index) = root else {
            return Ok(None);
        };
        let initial_path_capacity = self
            .limits
            .max_type_tree_depth
            .saturating_add(1)
            .min(self.nodes.len())
            .min(64);
        let mut path = Vec::new();
        try_reserve(
            &mut path,
            initial_path_capacity,
            "TPK TypeTree traversal path",
        )?;
        let mut output_index = 0usize;
        let root = self.build_node(usize::from(root_index), 0, &mut output_index, &mut path)?;
        let mut roots = Vec::new();
        try_reserve(&mut roots, 1, "TPK TypeTree roots")?;
        roots.push(root);
        Ok(Some(TypeTree { nodes: roots }))
    }

    fn build_node(
        &self,
        index: usize,
        level: usize,
        output_index: &mut usize,
        path: &mut Vec<usize>,
    ) -> Result<Node> {
        if level > self.limits.max_type_tree_depth {
            return Err(Error::limit(
                "TPK TypeTree depth",
                level,
                self.limits.max_type_tree_depth,
            ));
        }
        if *output_index >= self.limits.max_type_tree_nodes {
            return Err(Error::limit(
                "TPK TypeTree output nodes",
                output_index.saturating_add(1),
                self.limits.max_type_tree_nodes,
            ));
        }
        if path.contains(&index) {
            return Err(Error::parse(format!(
                "TPK node graph contains a cycle at node {index}"
            )));
        }
        path.try_reserve(1).map_err(|_| Error::Allocation {
            kind: "TPK TypeTree traversal path",
            requested: path.len().saturating_add(1),
        })?;
        path.push(index);
        let node = self
            .nodes
            .get(index)
            .ok_or_else(|| Error::parse(format!("TPK node index {index} out of range")))?;
        let type_name = self.strings.get(node.type_name as usize).ok_or_else(|| {
            Error::parse(format!(
                "TPK type string index {} out of range",
                node.type_name
            ))
        })?;
        let type_name = try_clone_string(type_name, "TPK TypeTree type name")?;
        let name = self.strings.get(node.name as usize).ok_or_else(|| {
            Error::parse(format!("TPK name string index {} out of range", node.name))
        })?;
        let name = try_clone_string(name, "TPK TypeTree field name")?;

        let current_index =
            i32::try_from(*output_index).map_err(|_| Error::Overflow("TPK output node index"))?;
        *output_index = output_index
            .checked_add(1)
            .ok_or(Error::Overflow("TPK output node index"))?;
        let mut children = Vec::new();
        children
            .try_reserve_exact(node.sub_nodes.len())
            .map_err(|_| Error::Allocation {
                kind: "TPK child nodes",
                requested: node.sub_nodes.len(),
            })?;
        for child_index in &node.sub_nodes {
            let child_level = level
                .checked_add(1)
                .ok_or(Error::Overflow("TPK TypeTree depth"))?;
            children.push(self.build_node(
                usize::from(*child_index),
                child_level,
                output_index,
                path,
            )?);
        }
        path.pop();

        Ok(Node {
            type_name,
            name,
            byte_size: node.byte_size,
            meta_flags: node.meta_flag as i32,
            children,
            level,
            version: i32::from(node.version),
            type_flags: i32::from(node.type_flags),
            index: Some(current_index),
            meta_flags_present: true,
            ..Node::default()
        })
    }

    pub(super) fn lookup_common_string_packed(
        &self,
        offset: u32,
        version: Option<u64>,
    ) -> Option<&str> {
        if version.is_none()
            && let Some(string_index) = self
                .latest_common_strings
                .as_ref()
                .and_then(|lookup| lookup.get(&offset))
        {
            return self
                .strings
                .get(usize::from(*string_index))
                .map(String::as_str);
        }
        match &self.common_strings {
            TpkCommonStrings::V1 {
                versions,
                string_indices,
            } => {
                let count = select_version(versions, version)
                    .map_or(string_indices.len(), |value| usize::from(*value));
                let mut current_offset = 0u32;
                for string_index in string_indices.iter().take(count) {
                    let string = self.strings.get(usize::from(*string_index))?;
                    if current_offset == offset {
                        return Some(string);
                    }
                    current_offset = current_offset
                        .checked_add(u32::try_from(string.len()).ok()?)?
                        .checked_add(1)?;
                }
                None
            }
            TpkCommonStrings::V2 { versions } => {
                let entries = select_version(versions, version)?;
                let string_index = entries
                    .iter()
                    .find(|(entry_offset, _)| u32::from(*entry_offset) == offset)
                    .map(|(_, string_index)| *string_index)?;
                self.strings
                    .get(usize::from(string_index))
                    .map(String::as_str)
            }
        }
    }
}
