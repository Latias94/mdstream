/// Unified resource bounds for [`crate::MdStream`].
///
/// Violations are rejected atomically before mutating canonical state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Limits {
    /// Maximum canonical UTF-8 source bytes retained in one document (default: 4 MiB).
    pub max_source_bytes: usize,
    /// Maximum live Content IR nodes in one document (default: 65,536).
    pub max_nodes: usize,
    /// Maximum AST nesting depth (default: 128).
    pub max_depth: usize,
    /// Maximum mutable frontier size allowed to auto-compile on `push` before checkpointing
    /// throttles intermediate compiles (default: 1 KiB; `flush()` and `finish()` always compile).
    pub immediate_compile_bytes: usize,
    /// Maximum retained link/footnote/citation definitions (default: 4,096).
    pub max_definitions: usize,
    /// Maximum reverse dependency edges from definition labels to root blocks (default: 32,768).
    pub max_definition_edges: usize,
    /// Maximum attributes allowed on a single custom block (default: 32).
    pub max_custom_attributes: usize,
    /// Maximum total bytes for node metadata strings such as info/url/title/attributes (default: 1 MiB).
    pub max_metadata_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_source_bytes: 4 * 1024 * 1024,
            max_nodes: 65_536,
            max_depth: 128,
            immediate_compile_bytes: 1024,
            max_definitions: 4_096,
            max_definition_edges: 32_768,
            max_custom_attributes: 32,
            max_metadata_bytes: 1024 * 1024,
        }
    }
}
