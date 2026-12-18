use std::io;

/// Everything that can go wrong while encoding or decoding USB/IP.
#[derive(Debug, thiserror::Error)]
pub enum ProtoError {
    /// Transport error, including a truncated stream (`UnexpectedEof`).
    #[error("i/o error: {0}")]
    Io(#[from] io::Error),
    /// The management header carried a protocol version other than 0x0111.
    #[error("unsupported USB/IP version {0:#06x}")]
    BadVersion(u16),
    /// Unknown management opcode or URB command.
    #[error("unknown command {0:#x}")]
    UnknownCommand(u32),
    /// A length from the wire (or from the caller) exceeds a hard bound.
    #[error("{what} too large: {value} > {max}")]
    TooLarge {
        what: &'static str,
        value: u64,
        max: u64,
    },
    /// A field holds a value that the protocol does not allow.
    #[error("invalid {0}")]
    Invalid(&'static str),
    /// The peer answered a management request with a nonzero status.
    #[error("peer reported error status {0}")]
    Remote(u32),
}

impl ProtoError {
    /// True when the peer closed the stream (cleanly or mid-message).
    pub fn is_eof(&self) -> bool {
        matches!(self, ProtoError::Io(e) if e.kind() == io::ErrorKind::UnexpectedEof)
    }
}

pub type Result<T> = std::result::Result<T, ProtoError>;
