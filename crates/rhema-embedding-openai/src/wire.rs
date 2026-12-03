//! The request and response shapes of `POST {base}/embeddings`, the
//! one contract every gateway in this family speaks.

use serde::{Deserialize, Serialize};

/// The request body. `dimensions` is optional because only some models
/// accept a shorter vector.
#[derive(Debug, Serialize)]
pub(crate) struct Request<'a> {
    pub(crate) model: &'a str,
    pub(crate) input: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) dimensions: Option<usize>,
}

/// The response body. `model` and `usage` are ignored; the vectors are
/// the product.
#[derive(Debug, Deserialize)]
pub(crate) struct Response {
    pub(crate) data: Vec<Item>,
}

/// One vector, with the position the vendor assigned it.
#[derive(Debug, Deserialize)]
pub(crate) struct Item {
    #[serde(default)]
    pub(crate) index: usize,
    pub(crate) embedding: Vec<f32>,
}
