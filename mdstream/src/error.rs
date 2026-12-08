use std::{fmt, str::Utf8Error};

/// Which configured resource limit rejected an operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum LimitKind {
    SourceBytes,
    Nodes,
    Depth,
    FrontierBytes,
    Definitions,
    DefinitionEdges,
    CustomAttributes,
    MetadataBytes,
}

impl LimitKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SourceBytes => "max_source_bytes",
            Self::Nodes => "max_nodes",
            Self::Depth => "max_depth",
            Self::FrontierBytes => "max_frontier_bytes",
            Self::Definitions => "max_definitions",
            Self::DefinitionEdges => "max_definition_edges",
            Self::CustomAttributes => "max_custom_attributes",
            Self::MetadataBytes => "max_metadata_bytes",
        }
    }
}

/// Typed, transactional error returned by [`crate::MdStream`].
///
/// Any error leaves the canonical document and streaming state unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamError {
    /// Input was appended after [`crate::MdStream::finish`] completed.
    Finished,
    /// A configured [`crate::Limits`] bound would be exceeded.
    LimitExceeded {
        kind: LimitKind,
        limit: usize,
        actual: usize,
    },
    /// Invalid custom block specification or syntax encountered during setup.
    InvalidCustomBlock(String),
}

impl fmt::Display for StreamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Finished => f.write_str("stream is already finalized; call reset() first"),
            Self::LimitExceeded {
                kind,
                limit,
                actual,
            } => write!(
                f,
                "stream limit `{}` exceeded: actual {actual} > limit {limit}",
                kind.as_str()
            ),
            Self::InvalidCustomBlock(msg) => write!(f, "invalid custom block: {msg}"),
        }
    }
}

impl std::error::Error for StreamError {}

/// Error returned by [`crate::MdStream::push_bytes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppendBytesError {
    InvalidUtf8(Utf8Error),
    Stream(StreamError),
}

impl fmt::Display for AppendBytesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUtf8(err) => write!(f, "invalid UTF-8 chunk: {err}"),
            Self::Stream(err) => fmt::Display::fmt(err, f),
        }
    }
}

impl std::error::Error for AppendBytesError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidUtf8(err) => Some(err),
            Self::Stream(err) => Some(err),
        }
    }
}

impl From<Utf8Error> for AppendBytesError {
    fn from(err: Utf8Error) -> Self {
        Self::InvalidUtf8(err)
    }
}

impl From<StreamError> for AppendBytesError {
    fn from(err: StreamError) -> Self {
        Self::Stream(err)
    }
}
