//! Wire-protocol decoding errors.

use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ProtoError {
    #[error("empty packet")]
    Empty,

    #[error("unknown packet type byte: {0:?}")]
    UnknownType(char),

    #[error("unknown engine.io packet type: {0}")]
    UnknownEngineType(u8),

    #[error("unknown socket.io packet type: {0}")]
    UnknownSocketType(u8),

    #[error("malformed packet header: {0}")]
    MalformedHeader(String),

    #[error("malformed payload framing: {0}")]
    MalformedFraming(String),

    #[error("invalid json payload: {0}")]
    Json(String),

    #[error("expected {expected} binary attachments, got {got}")]
    AttachmentCount { expected: usize, got: usize },

    #[error("invalid base64 payload: {0}")]
    Base64(String),

    #[error("invalid utf-8 in payload")]
    Utf8,
}

impl From<serde_json::Error> for ProtoError {
    fn from(e: serde_json::Error) -> Self {
        ProtoError::Json(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, ProtoError>;
