//! Error types for title generation.

/// Errors that can occur during title generation.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The model files were not found at the expected path.
    #[error("model not found at {0}; run with the `download` feature or place files manually")]
    ModelNotFound(String),

    /// Failed to load the model weights or tokenizer.
    #[error("failed to load model: {0}")]
    ModelLoad(String),

    /// Failed to tokenize the input prompt.
    #[error("tokenization failed: {0}")]
    Tokenize(String),

    /// Failed during model inference.
    #[error("inference failed: {0}")]
    Inference(String),

    /// Failed to decode the output tokens.
    #[error("decode failed: {0}")]
    Decode(String),

    /// The generated title failed validation (too long, repetitive, etc).
    #[error("invalid title: {0}")]
    InvalidTitle(String),

    /// Failed to download the model.
    #[error("download failed: {0}")]
    Download(String),
}

impl From<candle_core::Error> for Error {
    fn from(e: candle_core::Error) -> Self {
        Error::Inference(e.to_string())
    }
}
