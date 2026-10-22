//! TypeTree metadata and lossless dynamic object codecs.
//!
//! Node models, interchange formats, shared records, and object codecs have
//! separate implementations. This module preserves the complete TypeTree API.

mod blob;
mod codec;
mod json;
mod legacy;
mod node;
mod records;
mod shared;
mod tree;
mod util;

pub use blob::{
    dump_blob, dump_blob_with_limits, parse_blob, parse_blob_endian, parse_blob_with_limits,
    read_blob, write_blob,
};
pub(crate) use codec::scan_pptrs_with_options;
pub use codec::{
    CodecOptions, ReferencedType, ReferencedTypeResolver, deserialize, deserialize_map,
    deserialize_with_limits, deserialize_with_options, serialize, serialize_with_limits,
    serialize_with_options,
};
pub use legacy::{
    dump_old, dump_old_with_limits, parse_old, parse_old_endian, parse_old_with_limits, read_old,
    write_old,
};
pub use node::{Node, TypeTree};
pub use records::{TypeTreeNodeInfo, TypeTreeNodeInfoHandler};
pub(crate) use shared::{clone_tree_with_limits, resolve_shared_tree};

const ALIGN_BYTES: i32 = 0x4000;
const MAX_CODEC_RECURSION_DEPTH: usize = 512;
const SHARED_SUBTREE: i32 = 0x20;

#[cfg(test)]
mod tests;
