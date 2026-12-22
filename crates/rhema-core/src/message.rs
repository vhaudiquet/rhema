//! Conversation content: roles, content blocks, and messages.
//!
//! A [`Message`] is a role plus an ordered list of [`Content`] blocks, so one
//! assistant turn can mix text and several [`ToolCall`]s. All types are
//! `serde`-friendly: the driver must be able to checkpoint a session
//! containing them (SPEC.md §6).

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::blob::{BlobError, BlobRef};

use crate::tool::{ToolCall, ToolResult};

/// Who authored a [`Message`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// System prompt.
    System,
    /// Human turn, or a driver-injected inbox item.
    User,
    /// Model turn.
    Assistant,
    /// Tool result, answering a prior [`ToolCall`].
    Tool,
}

/// One block of a message's content.
///
/// Serialized untagged: `Text` is a bare JSON string, the tool blocks are
/// objects whose field sets distinguish them, and [`Image`], tried last,
/// is the remaining `{media_type, data}` object shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
#[non_exhaustive]
pub enum Content {
    /// Plain text.
    Text(String),
    /// A tool invocation requested by the model.
    ToolCall(ToolCall),
    /// A result answering a prior [`ToolCall`].
    ToolResult(ToolResult),
    /// An inline image, carried as base64.
    Image(Image),
}

/// One turn of the conversation, authored by [`Role`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    /// Author of this turn.
    pub role: Role,
    /// Ordered content blocks; a single turn may mix text and tool blocks.
    pub content: Vec<Content>,
    /// Consumer-owned notes about this message, keyed by consumer name
    /// (a frontend's display notes, say). The engine and the tool loop
    /// never read them: they exist so a frontend can record a display
    /// decision beside the text it made and find it again after a
    /// checkpoint. A provider reads only its own reserved wire-state
    /// key (the OpenAI-compatible core's opaque reasoning replay).
    /// Serde-defaulted and skipped when empty, so files written before
    /// the field existed load without it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub annotations: BTreeMap<String, serde_json::Value>,
}

impl Message {
    /// A single-text-block message.
    pub fn text(role: Role, text: impl Into<String>) -> Self {
        Self {
            role,
            content: vec![Content::Text(text.into())],
            annotations: BTreeMap::new(),
        }
    }

    /// A message whose text is followed by one [`Content::Image`] block per
    /// image; with no images, exactly [`Message::text`].
    pub fn text_with_images(role: Role, text: impl Into<String>, images: Vec<Image>) -> Self {
        let mut content = Vec::with_capacity(images.len() + 1);
        content.push(Content::Text(text.into()));
        content.extend(images.into_iter().map(Content::Image));
        Self {
            role,
            content,
            annotations: BTreeMap::new(),
        }
    }

    /// Records `data` for `consumer` on this message, replacing any note
    /// the same consumer left before.
    pub fn annotate(&mut self, consumer: impl Into<String>, data: serde_json::Value) {
        self.annotations.insert(consumer.into(), data);
    }

    /// The note `consumer` left on this message, if any.
    pub fn annotation(&self, consumer: &str) -> Option<&serde_json::Value> {
        self.annotations.get(consumer)
    }

    /// A user message carrying `text`; the shorthand for
    /// `Message::text(Role::User, text)`.
    pub fn user(text: impl Into<String>) -> Self {
        Self::text(Role::User, text)
    }
}

impl From<&str> for Message {
    /// A bare string is a user message; see [`Message::user`].
    fn from(text: &str) -> Self {
        Self::user(text)
    }
}

impl From<String> for Message {
    /// An owned string is a user message; see [`Message::user`].
    fn from(text: String) -> Self {
        Self::user(text)
    }
}

/// The image formats every target provider API accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageMediaType {
    /// PNG.
    Png,
    /// JPEG.
    Jpeg,
    /// GIF.
    Gif,
    /// WebP.
    Webp,
}

impl ImageMediaType {
    /// The full MIME type, as the provider wire expects.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
        }
    }

    /// Parses a full MIME type, case-insensitive and trimmed; abbreviations
    /// like `jpg` and formats outside the accepted set return `None`.
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "image/png" => Some(Self::Png),
            "image/jpeg" => Some(Self::Jpeg),
            "image/gif" => Some(Self::Gif),
            "image/webp" => Some(Self::Webp),
            _ => None,
        }
    }

    /// Detects the format from the file's magic bytes; `None` for empty,
    /// truncated, or unrecognized input.
    pub fn sniff(bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some(Self::Png)
        } else if bytes.starts_with(b"\xff\xd8\xff") {
            Some(Self::Jpeg)
        } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
            Some(Self::Gif)
        } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
            Some(Self::Webp)
        } else {
            None
        }
    }
}

/// An image a message carries.
///
/// `data` is the base64 encoding of the file bytes: no `data:` prefix, no
/// MIME header, no newlines. Provider adapters shape it for their wire
/// format, so the block round-trips through session checkpoints.
///
/// The bytes may live in the message or in a
/// [`BlobStore`](crate::blob::BlobStore): an image under
/// [`INLINE_LIMIT`](crate::blob::INLINE_LIMIT) decoded bytes stays
/// inline, a screenshot moves to the store and the message keeps a
/// [`BlobRef`]. Either way a clone hands out another handle, never
/// another copy of the pixels: a session holds every screenshot it ever
/// sent and every clone of a message would otherwise carry a megabyte
/// each.
#[derive(Clone)]
pub struct Image {
    /// The format of the decoded bytes.
    pub media_type: ImageMediaType,
    data: ImageData,
}

/// Where an image's bytes are.
#[derive(Clone)]
enum ImageData {
    /// Carried in the message, base64 text.
    Inline(Arc<str>),
    /// Held by a store, named by the message.
    Blob(Arc<BlobRef>),
}

impl Image {
    /// An image from its format and base64-encoded data.
    pub fn new(media_type: ImageMediaType, data: impl Into<Arc<str>>) -> Self {
        Self {
            media_type,
            data: ImageData::Inline(data.into()),
        }
    }

    /// An image whose bytes a store holds.
    pub fn from_blob(media_type: ImageMediaType, blob: BlobRef) -> Self {
        Self {
            media_type,
            data: ImageData::Blob(Arc::new(blob)),
        }
    }

    /// Whether the bytes live in a store rather than in the message.
    pub fn is_blob(&self) -> bool {
        matches!(self.data, ImageData::Blob(_))
    }

    /// The inline base64 text, when the bytes ride in the message.
    pub fn inline_data(&self) -> Option<&str> {
        match &self.data {
            ImageData::Inline(text) => Some(text),
            ImageData::Blob(_) => None,
        }
    }

    /// The handle on the stored bytes, when the image is stored.
    pub fn blob(&self) -> Option<&BlobRef> {
        match &self.data {
            ImageData::Blob(blob) => Some(blob),
            ImageData::Inline(_) => None,
        }
    }

    /// The decoded length, read from the base64 length for an inline
    /// image and from the ref for a stored one.
    pub fn byte_len(&self) -> u64 {
        match &self.data {
            ImageData::Inline(text) => crate::blob::decoded_len(text),
            ImageData::Blob(blob) => blob.byte_len(),
        }
    }

    /// Whether the image's bytes are reachable: always, inline; for a
    /// stored image, whether the store still has them.
    pub fn is_available(&self) -> bool {
        match &self.data {
            ImageData::Inline(_) => true,
            ImageData::Blob(blob) => blob.contains(),
        }
    }

    /// The decoded bytes: decode the inline text, or read the store.
    pub fn read_bytes(&self) -> Result<Arc<[u8]>, BlobError> {
        match &self.data {
            ImageData::Inline(text) => {
                crate::blob::decode(text).map(|bytes| Arc::from(bytes.into_boxed_slice()))
            }
            ImageData::Blob(blob) => blob.read(),
        }
    }

    /// What an adapter sends in place of an image whose bytes the store
    /// cannot produce: a note naming the loss, so the turn keeps its
    /// shape and the model knows the picture is gone.
    pub fn unavailable_note(&self) -> String {
        crate::blob::missing_note(self.media_type)
    }

    /// The bare base64 the wire wants: the inline text as it stands, or
    /// the stored bytes encoded here, so only images a request actually
    /// sends pay the encoding.
    pub fn base64(&self) -> Result<Arc<str>, BlobError> {
        match &self.data {
            ImageData::Inline(text) => Ok(Arc::clone(text)),
            ImageData::Blob(blob) => Ok(Arc::from(crate::blob::encode(&blob.read()?))),
        }
    }
}

impl fmt::Debug for Image {
    /// Never prints the payload: a log line naming an image should not
    /// carry a megabyte of base64.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Image")
            .field("media_type", &self.media_type)
            .field("bytes", &self.byte_len())
            .field("stored", &self.is_blob())
            .finish()
    }
}

impl PartialEq for Image {
    fn eq(&self, other: &Self) -> bool {
        self.media_type == other.media_type
            && match (&self.data, &other.data) {
                (ImageData::Inline(a), ImageData::Inline(b)) => a == b,
                (ImageData::Blob(a), ImageData::Blob(b)) => a == b,
                _ => false,
            }
    }
}

impl Serialize for Image {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        crate::blob::serialize_image(self, serializer)
    }
}

impl<'de> Deserialize<'de> for Image {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        crate::blob::deserialize_image(deserializer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool::ToolCall;

    #[test]
    fn message_round_trips_through_serde() {
        let message = Message {
            annotations: Default::default(),
            role: Role::Assistant,
            content: vec![
                Content::Text("running the check".into()),
                Content::ToolCall(ToolCall {
                    id: "call_1".into(),
                    name: "cargo_test".into(),
                    args: serde_json::json!({ "package": "rhema-core" }),

                    provider_data: serde_json::Value::Null,
                }),
            ],
        };
        let json = serde_json::to_string(&message).unwrap();
        let back: Message = serde_json::from_str(&json).unwrap();
        assert_eq!(back, message);
    }

    #[test]
    fn a_message_without_annotations_keeps_the_pre_annotation_shape() {
        let json = serde_json::to_string(&Message::user("hi")).unwrap();
        assert!(!json.contains("annotations"));
        let back: Message = serde_json::from_str(&json).unwrap();
        assert_eq!(back, Message::user("hi"));
    }

    #[test]
    fn an_annotation_rides_the_message_through_serde() {
        let mut message = Message::user("hi");
        message.annotate("consumer", serde_json::json!({ "note": 1 }));
        assert_eq!(
            message.annotation("consumer"),
            Some(&serde_json::json!({ "note": 1 }))
        );
        assert!(message.annotation("someone-else").is_none());
        let back: Message =
            serde_json::from_str(&serde_json::to_string(&message).unwrap()).unwrap();
        assert_eq!(back, message);
    }

    #[test]
    fn image_block_round_trips_through_serde() {
        let message = Message::text_with_images(
            Role::User,
            "what is in this picture?",
            vec![Image::new(ImageMediaType::Png, "aGVsbG8=")],
        );
        let json = serde_json::to_string(&message).unwrap();
        assert!(json.contains("\"media_type\":\"png\""), "{json}");
        assert!(json.contains("aGVsbG8="), "{json}");

        let back: Message = serde_json::from_str(&json).unwrap();
        assert_eq!(back, message);
    }

    #[test]
    fn untagged_content_keeps_the_variants_disjoint() {
        let image: Content =
            serde_json::from_str(r#"{"media_type":"png","data":"aGVsbG8="}"#).unwrap();
        assert_eq!(
            image,
            Content::Image(Image::new(ImageMediaType::Png, "aGVsbG8="))
        );

        let call: Content = serde_json::from_str(
            r#"{"id":"call_1","name":"cargo_test","args":{},"provider_data":null}"#,
        )
        .unwrap();
        assert_eq!(
            call,
            Content::ToolCall(ToolCall {
                id: "call_1".into(),
                name: "cargo_test".into(),
                args: serde_json::json!({}),
                provider_data: serde_json::Value::Null,
            })
        );

        assert!(serde_json::from_str::<Content>(r#"{"foo":1}"#).is_err());
    }

    #[test]
    fn media_type_parse_accepts_only_full_mime_types() {
        assert_eq!(
            ImageMediaType::parse(" image/PNG "),
            Some(ImageMediaType::Png)
        );
        assert_eq!(
            ImageMediaType::parse("Image/JPEG"),
            Some(ImageMediaType::Jpeg)
        );
        assert_eq!(
            ImageMediaType::parse("image/gif"),
            Some(ImageMediaType::Gif)
        );
        assert_eq!(
            ImageMediaType::parse("IMAGE/WEBP"),
            Some(ImageMediaType::Webp)
        );
        assert_eq!(ImageMediaType::parse("jpg"), None);
        assert_eq!(ImageMediaType::parse("image/svg+xml"), None);
        assert_eq!(ImageMediaType::parse(""), None);
    }

    #[test]
    fn media_type_sniff_detects_file_magic() {
        assert_eq!(
            ImageMediaType::sniff(b"\x89PNG\r\n\x1a\n\x00\x00"),
            Some(ImageMediaType::Png)
        );
        assert_eq!(
            ImageMediaType::sniff(b"\xff\xd8\xff\xe0rest"),
            Some(ImageMediaType::Jpeg)
        );
        assert_eq!(
            ImageMediaType::sniff(b"GIF89a...."),
            Some(ImageMediaType::Gif)
        );
        assert_eq!(
            ImageMediaType::sniff(b"GIF87a...."),
            Some(ImageMediaType::Gif)
        );
        assert_eq!(
            ImageMediaType::sniff(b"RIFF\x24\x00\x00\x00WEBPVP8 "),
            Some(ImageMediaType::Webp)
        );
        // Truncated past any magic, and garbage.
        assert_eq!(ImageMediaType::sniff(b"\x89PNG"), None);
        assert_eq!(ImageMediaType::sniff(b"RIFF\x24\x00\x00\x00WEB"), None);
        assert_eq!(ImageMediaType::sniff(b"not an image"), None);
        assert_eq!(ImageMediaType::sniff(b""), None);
    }

    #[test]
    fn text_with_images_lays_out_text_then_images() {
        let images = vec![
            Image::new(ImageMediaType::Png, "first"),
            Image::new(ImageMediaType::Jpeg, "second"),
        ];
        let message = Message::text_with_images(Role::User, "look", images);
        assert_eq!(
            message.content,
            vec![
                Content::Text("look".into()),
                Content::Image(Image::new(ImageMediaType::Png, "first")),
                Content::Image(Image::new(ImageMediaType::Jpeg, "second")),
            ]
        );

        assert_eq!(
            Message::text_with_images(Role::User, "look", Vec::new()),
            Message::text(Role::User, "look")
        );
    }
}
