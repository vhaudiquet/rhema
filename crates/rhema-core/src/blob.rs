//! Image bytes kept outside the message.
//!
//! A session can hold hundreds of screenshots, and the screenshots are
//! the bulk of it. A [`BlobStore`] holds those bytes (a directory beside
//! the session file, an object store, whatever a driver has), and the
//! message keeps a [`BlobRef`]: an id, a length, and a handle back to
//! the store. Cloning a message clones the handle, so the history, the
//! request built from it, and the transcript mirror all share one buffer
//! per screenshot, and the bytes stay off the heap until a request
//! actually sends them.
//!
//! Inline images stay supported: small ones never leave the message, and
//! a hand-written session file with `data` still loads. When a store is
//! installed for the thread ([`with_store`]), deserialization moves an
//! inline image above [`INLINE_LIMIT`] into the store, and serialization
//! does the same, so a session written by a build with a store never
//! grows its base64 again.

use std::cell::RefCell;
use std::fmt;
use std::sync::Arc;

use serde::de::{self, MapAccess, Visitor};
use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::message::{Content, Image, ImageMediaType, Message};
use crate::session::Session;

/// The largest image, in decoded bytes, that stays inline in a message.
/// Below this the round trip through the session file is cheaper than a
/// file of its own, and the tests' small fixtures keep their shape.
pub const INLINE_LIMIT: u64 = 4096;

/// The id a blob is stored under: the blake3 digest of the decoded
/// bytes, 64 lowercase hex digits.
///
/// Validated on construction, so a hand-edited session file cannot name
/// a path outside its store.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct BlobId(String);

impl BlobId {
    /// The hex length of a [`BlobId`].
    pub const HEX_LEN: usize = 64;

    /// A blob id from its hex form; only 64 lowercase hex digits pass.
    pub fn new(raw: impl Into<String>) -> Result<Self, BlobError> {
        let raw = raw.into();
        if raw.len() == Self::HEX_LEN
            && raw
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            Ok(Self(raw))
        } else {
            Err(BlobError::BadId(raw))
        }
    }

    /// The id's hex form, the blob's file name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for BlobId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::new(raw).map_err(de::Error::custom)
    }
}

/// A message's handle on image bytes the store holds.
///
/// `len` is the decoded byte count, checked against the file on read: a
/// truncated blob is a corruption, not a shorter image.
#[derive(Clone)]
pub struct BlobRef {
    id: BlobId,
    len: u64,
    store: Option<Arc<dyn BlobStore>>,
}

impl BlobRef {
    /// A handle on `id`, `len` decoded bytes long, read back through
    /// `store`. A ref with no store reads as missing.
    pub fn new(id: BlobId, len: u64, store: Option<Arc<dyn BlobStore>>) -> Self {
        Self { id, len, store }
    }

    /// The blob's id.
    pub fn id(&self) -> &BlobId {
        &self.id
    }

    /// The decoded length the store wrote.
    pub fn byte_len(&self) -> u64 {
        self.len
    }

    /// Whether the store still has the bytes, checked without reading
    /// them: a resume walks hundreds of refs and must not pull every
    /// screenshot through memory to find out.
    pub fn contains(&self) -> bool {
        match &self.store {
            Some(store) => store.contains(&self.id, self.len),
            None => false,
        }
    }

    /// The decoded bytes, read from the store.
    pub fn read(&self) -> Result<Arc<[u8]>, BlobError> {
        match &self.store {
            Some(store) => store.read(&self.id, self.len),
            None => Err(BlobError::Missing(self.id.0.clone())),
        }
    }
}

impl fmt::Debug for BlobRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BlobRef")
            .field("id", &self.id)
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

impl PartialEq for BlobRef {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.len == other.len
    }
}

/// Why a blob could not be read or written.
#[derive(Debug, thiserror::Error)]
pub enum BlobError {
    /// The store does not have the bytes the message names.
    #[error("image bytes missing from the store: {0}")]
    Missing(String),
    /// The store has something, but not what the message expected.
    #[error("image bytes unreadable: {0}")]
    Unreadable(String),
    /// A blob id that is not 64 lowercase hex digits.
    #[error("image blob id {0:?} is not 64 lowercase hex digits")]
    BadId(String),
}

/// Where an image's bytes live between the message that names them and
/// the request that sends them.
///
/// Implementations are shared across threads and hold no session state:
/// [`read`](Self::read) answers one id, [`put`](Self::put) stores one
/// image and answers the id it landed under.
pub trait BlobStore: Send + Sync {
    /// The decoded bytes of `id`, checked against `len`.
    fn read(&self, id: &BlobId, len: u64) -> Result<Arc<[u8]>, BlobError>;

    /// Whether `id` is there with `len` decoded bytes, answered without
    /// reading them.
    fn contains(&self, id: &BlobId, len: u64) -> bool;

    /// Stores `bytes` and answers the id and decoded length they are
    /// known by. Storing the same bytes twice is a no-op.
    fn put(&self, bytes: &[u8], media_type: ImageMediaType) -> Result<(BlobId, u64), BlobError>;
}

thread_local! {
    /// The store this thread's serializations externalize into and its
    /// deserializations read back through.
    static ACTIVE: RefCell<Option<Arc<dyn BlobStore>>> = const { RefCell::new(None) };
}

/// Runs `f` with `store` installed as the thread's blob store.
///
/// Serialization moves inline images above [`INLINE_LIMIT`] into it,
/// deserialization does the same on the way in and binds every `blob`
/// reference it meets to it, and [`active_store`] answers it. The
/// previous store, if any, is restored afterwards.
pub fn with_store<R>(store: Option<Arc<dyn BlobStore>>, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<Arc<dyn BlobStore>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let previous = self.0.take();
            ACTIVE.with(|active| *active.borrow_mut() = previous);
        }
    }
    let previous = ACTIVE.with(|active| active.borrow().clone());
    ACTIVE.with(|active| *active.borrow_mut() = store);
    let _restore = Restore(previous);
    f()
}

/// The store installed for this thread, if any.
pub fn active_store() -> Option<Arc<dyn BlobStore>> {
    ACTIVE.with(|active| active.borrow().clone())
}

/// The decoded length of a base64 string, without decoding it.
pub(crate) fn decoded_len(base64: &str) -> u64 {
    let len = base64.len();
    if len == 0 {
        return 0;
    }
    let padding = base64.bytes().rev().take(2).filter(|b| *b == b'=').count();
    // A hand-written file can carry a payload too short to be base64 at
    // all; the size is a label, the decode is what refuses it.
    (len as u64 / 4 * 3).saturating_sub(padding as u64)
}

/// Decodes a base64 image payload.
pub(crate) fn decode(base64: &str) -> Result<Vec<u8>, BlobError> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(base64.as_bytes())
        .map_err(|err| BlobError::Unreadable(format!("base64: {err}")))
}

/// Encodes image bytes as the bare base64 the wire carries.
pub(crate) fn encode(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Serializes an [`Image`]: `media_type` with `data`, or with `blob` and
/// `len`. An inline image above [`INLINE_LIMIT`] moves into the thread's
/// store on the way out, so a session never re-grows its base64.
pub(crate) fn serialize_image<S: Serializer>(
    image: &Image,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    use serde::ser::Error as _;
    let mut map = serializer.serialize_struct("Image", 3)?;
    map.serialize_field("media_type", &image.media_type)?;
    match image.inline_data() {
        Some(text) if image.byte_len() > INLINE_LIMIT => match active_store() {
            Some(store) => {
                let bytes = decode(text).map_err(S::Error::custom)?;
                let (id, len) = store
                    .put(&bytes, image.media_type)
                    .map_err(S::Error::custom)?;
                map.serialize_field("blob", id.as_str())?;
                map.serialize_field("len", &len)?;
            }
            None => map.serialize_field("data", text)?,
        },
        Some(text) => map.serialize_field("data", text)?,
        None => {
            let blob = image
                .blob()
                .ok_or_else(|| S::Error::custom("an image carries no bytes"))?;
            // A reference re-homes into the store this write targets,
            // when that store does not have the bytes and the old one
            // still does. A blob nobody can produce is written as it
            // stands: the next load degrades it to a note, and saving
            // the rest of the conversation is still possible.
            let active = active_store();
            if active.is_none() {
                // A backend with no blob store of its own (SQLite, a
                // hosted agent) keeps the session self-contained: the
                // bytes go back inline rather than dangling.
                return match blob.read() {
                    Ok(bytes) => {
                        map.serialize_field("data", &encode(&bytes))?;
                        map.end()
                    }
                    Err(_) => {
                        map.serialize_field("blob", blob.id().as_str())?;
                        map.serialize_field("len", &blob.byte_len())?;
                        map.end()
                    }
                };
            }
            let rehomed = match active {
                Some(store) if !store.contains(blob.id(), blob.byte_len()) => blob
                    .read()
                    .and_then(|bytes| store.put(&bytes, image.media_type))
                    .ok(),
                _ => None,
            };
            match rehomed {
                Some((id, len)) => {
                    map.serialize_field("blob", id.as_str())?;
                    map.serialize_field("len", &len)?;
                }
                None => {
                    map.serialize_field("blob", blob.id().as_str())?;
                    map.serialize_field("len", &blob.byte_len())?;
                }
            }
        }
    }
    map.end()
}

/// Deserializes an [`Image`] from either inline `data` or `blob` + `len`.
///
/// With a store installed, an inline payload above [`INLINE_LIMIT`] is
/// written into it and the image comes back as a reference: resuming an
/// old session migrates it in the same pass that parses it.
pub(crate) fn deserialize_image<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Image, D::Error> {
    struct ImageVisitor;

    #[derive(Deserialize)]
    #[serde(field_identifier, rename_all = "snake_case")]
    enum Field {
        MediaType,
        Data,
        Blob,
        Len,
        #[serde(other)]
        Other,
    }

    impl<'de> Visitor<'de> for ImageVisitor {
        type Value = Image;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an image with `media_type` and `data`, or `blob` and `len`")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Image, A::Error> {
            let mut media_type: Option<ImageMediaType> = None;
            let mut data: Option<String> = None;
            let mut blob: Option<String> = None;
            let mut len: Option<u64> = None;
            while let Some(field) = map.next_key::<Field>()? {
                match field {
                    Field::MediaType => media_type = Some(map.next_value()?),
                    Field::Data => data = Some(map.next_value()?),
                    Field::Blob => blob = Some(map.next_value()?),
                    Field::Len => len = Some(map.next_value()?),
                    Field::Other => {
                        map.next_value::<de::IgnoredAny>()?;
                    }
                }
            }
            let media_type = media_type.ok_or_else(|| de::Error::missing_field("media_type"))?;
            match (data, blob) {
                (Some(data), None) => {
                    let inline = Image::new(media_type, data);
                    let store = active_store();
                    match store {
                        Some(store) if inline.byte_len() > INLINE_LIMIT => {
                            let text = inline.inline_data().unwrap_or_default();
                            let bytes = decode(text).map_err(de::Error::custom)?;
                            let (id, len) =
                                store.put(&bytes, media_type).map_err(de::Error::custom)?;
                            Ok(Image::from_blob(
                                media_type,
                                BlobRef::new(id, len, Some(store)),
                            ))
                        }
                        _ => Ok(inline),
                    }
                }
                (None, Some(blob)) => {
                    let id = BlobId::new(blob).map_err(de::Error::custom)?;
                    let len = len.ok_or_else(|| de::Error::missing_field("len"))?;
                    Ok(Image::from_blob(
                        media_type,
                        BlobRef::new(id, len, active_store()),
                    ))
                }
                _ => Err(de::Error::custom(
                    "an image carries either `data`, or `blob` with `len`",
                )),
            }
        }
    }

    deserializer.deserialize_map(ImageVisitor)
}

/// Moves every inline image above [`INLINE_LIMIT`] into `store`, in
/// place, and answers how many moved.
///
/// This is what keeps a live session from growing: the image the tool
/// just staged becomes a reference on the next checkpoint, so the
/// history holds the screenshot's name, not its bytes, for the rest of
/// the conversation.
pub fn externalize(messages: &mut [Message], store: &Arc<dyn BlobStore>) -> usize {
    let mut moved = 0;
    for message in messages {
        for block in &mut message.content {
            match block {
                Content::Image(image) => moved += externalize_image(image, store),
                Content::ToolResult(result) => {
                    for image in &mut result.images {
                        moved += externalize_image(image, store);
                    }
                }
                _ => {}
            }
        }
    }
    moved
}

/// Moves one image into `store`; `0` when it is small, stored already,
/// or could not be written (the inline copy stays, nothing is lost).
fn externalize_image(image: &mut Image, store: &Arc<dyn BlobStore>) -> usize {
    let Some(text) = image.inline_data() else {
        return 0;
    };
    if image.byte_len() <= INLINE_LIMIT {
        return 0;
    }
    let media_type = image.media_type;
    let Ok(bytes) = decode(text) else {
        return 0;
    };
    let Ok((id, len)) = store.put(&bytes, media_type) else {
        return 0;
    };
    *image = Image::from_blob(media_type, BlobRef::new(id, len, Some(Arc::clone(store))));
    1
}

/// Replaces every image whose bytes the store cannot produce with a text
/// note, and answers how many were replaced.
///
/// A session whose blobs were deleted still resumes: the conversation is
/// intact, the model learns the pixels are gone, and zoom says so too.
/// Runs after a load, when the refs already carry their store.
pub fn degrade_missing_blobs(session: &mut Session) -> usize {
    let mut missing = 0;
    for message in &mut session.history {
        let mut content = Vec::with_capacity(message.content.len());
        for block in std::mem::take(&mut message.content) {
            match block {
                Content::Image(image) if image.blob().is_some_and(|blob| !blob.contains()) => {
                    missing += 1;
                    content.push(Content::Text(missing_note(image.media_type)));
                }
                Content::ToolResult(mut result) => {
                    let mut kept = Vec::with_capacity(result.images.len());
                    for image in std::mem::take(&mut result.images) {
                        if image.blob().is_some_and(|blob| !blob.contains()) {
                            missing += 1;
                            if !result.content.is_empty() && !result.content.ends_with('\n') {
                                result.content.push('\n');
                            }
                            result.content.push_str(&missing_note(image.media_type));
                        } else {
                            kept.push(image);
                        }
                    }
                    result.images = kept;
                    content.push(Content::ToolResult(result));
                }
                other => content.push(other),
            }
        }
        message.content = content;
    }
    missing
}

/// What a lost image leaves in its place.
pub fn missing_note(media_type: ImageMediaType) -> String {
    format!(
        "[image: {}; its bytes are missing from the session store]",
        media_type.as_str()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::Role;
    use crate::tool::ToolResult;
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// A store with no filesystem behind it.
    #[derive(Debug, Default)]
    struct Memory {
        blobs: Mutex<HashMap<String, Arc<[u8]>>>,
    }

    /// A stable 64-hex name for `bytes`: content addressing is the
    /// store's business, the test only needs a valid id.
    fn digest(bytes: &[u8]) -> String {
        let mut out = String::with_capacity(64);
        for index in 0..32usize {
            let byte = bytes.get(index).copied().unwrap_or(0)
                ^ bytes.get(index + 32).copied().unwrap_or(0)
                ^ index as u8;
            out.push_str(&format!("{byte:02x}"));
        }
        out
    }

    impl BlobStore for Memory {
        fn read(&self, id: &BlobId, _len: u64) -> Result<Arc<[u8]>, BlobError> {
            self.blobs
                .lock()
                .unwrap()
                .get(id.as_str())
                .cloned()
                .ok_or_else(|| BlobError::Missing(id.as_str().to_owned()))
        }

        fn contains(&self, id: &BlobId, _len: u64) -> bool {
            self.blobs.lock().unwrap().contains_key(id.as_str())
        }

        fn put(&self, bytes: &[u8], _media: ImageMediaType) -> Result<(BlobId, u64), BlobError> {
            let id = BlobId::new(digest(bytes)).unwrap();
            self.blobs
                .lock()
                .unwrap()
                .entry(id.as_str().to_owned())
                .or_insert_with(|| Arc::from(bytes.to_vec().into_boxed_slice()));
            Ok((id, bytes.len() as u64))
        }
    }

    fn big() -> (Vec<u8>, String) {
        let bytes: Vec<u8> = (0..9000u32).map(|index| (index % 256) as u8).collect();
        let text = crate::blob::encode(&bytes);
        (bytes, text)
    }

    #[test]
    fn a_big_inline_image_moves_into_the_store_when_it_is_written() {
        let memory = Arc::new(Memory::default());
        let store = Arc::clone(&memory) as Arc<dyn BlobStore>;
        let (_bytes, text) = big();
        let image = Image::new(ImageMediaType::Png, text.as_str());
        let json = with_store(Some(Arc::clone(&store)), || {
            serde_json::to_string(&image).unwrap()
        });
        assert!(json.contains("\"blob\""), "{json}");
        assert!(!json.contains(&text), "the payload left the message");
        assert_eq!(memory.blobs.lock().unwrap().len(), 1);
    }

    #[test]
    fn an_old_file_is_migrated_on_the_way_in_and_reads_back_unchanged() {
        let store = Arc::new(Memory::default()) as Arc<dyn BlobStore>;
        let (_bytes, text) = big();
        let json = format!(r#"{{"media_type":"png","data":"{text}"}}"#);
        let image: Image = with_store(Some(Arc::clone(&store)), || {
            serde_json::from_str(&json).unwrap()
        });
        assert!(image.is_blob(), "a resume moves the pixels out");
        assert_eq!(image.byte_len(), 9000);
        assert_eq!(&*image.base64().unwrap(), text);
    }

    #[test]
    fn a_payload_too_short_to_be_base64_does_not_underflow() {
        let image = Image::new(ImageMediaType::Png, "=");
        assert_eq!(image.byte_len(), 0);
        let image = Image::new(ImageMediaType::Png, "a");
        assert_eq!(image.byte_len(), 0);
    }

    #[test]
    fn a_small_image_stays_inline_and_round_trips_verbatim() {
        let json = with_store(None, || {
            serde_json::to_string(&Image::new(ImageMediaType::Png, "aGk=")).unwrap()
        });
        assert_eq!(json, r#"{"media_type":"png","data":"aGk="}"#);
        let image: Image = with_store(None, || serde_json::from_str(&json).unwrap());
        assert_eq!(image.inline_data(), Some("aGk="));
        assert_eq!(image.byte_len(), 2);
    }

    #[test]
    fn a_reference_with_no_store_reads_as_the_note() {
        let json = r#"{"media_type":"jpeg","blob":"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef","len":42}"#;
        let image: Image = with_store(None, || serde_json::from_str(json).unwrap());
        assert!(image.is_blob());
        assert!(image.base64().is_err());
        assert!(image.unavailable_note().contains("image/jpeg"));
    }

    #[test]
    fn a_session_holding_a_reference_names_a_bad_id_rather_than_reading_it() {
        let json = r#"{"media_type":"jpeg","blob":"../../etc/passwd","len":42}"#;
        let err = with_store(None, || serde_json::from_str::<Image>(json).unwrap_err());
        assert!(err.to_string().contains("64 lowercase hex"), "{err}");
    }

    #[test]
    fn externalize_moves_history_images_and_degrades_what_the_store_lost() {
        let memory = Arc::new(Memory::default());
        let store = Arc::clone(&memory) as Arc<dyn BlobStore>;
        let (_bytes, text) = big();
        let mut session = Session {
            history: vec![
                Message::text_with_images(
                    Role::User,
                    "look",
                    vec![Image::new(ImageMediaType::Png, text.as_str())],
                ),
                Message {
                    annotations: Default::default(),
                    role: Role::Tool,
                    content: vec![Content::ToolResult(ToolResult {
                        id: "call_1".into(),
                        content: "shot".into(),
                        is_error: false,
                        code: None,
                        images: vec![Image::new(ImageMediaType::Png, text.as_str())],
                    })],
                },
            ],
            ..Session::default()
        };
        assert_eq!(externalize(&mut session.history, &store), 2);
        assert!(session.history[0].content.iter().all(|block| match block {
            Content::Image(image) => image.is_blob() && image.is_available(),
            _ => true,
        }));

        memory.blobs.lock().unwrap().clear();
        assert_eq!(degrade_missing_blobs(&mut session), 2);
        let note = session.history[0]
            .content
            .iter()
            .find_map(|block| match block {
                Content::Text(text) if text.contains("missing") => Some(text.clone()),
                _ => None,
            })
            .expect("a note stands in");
        assert!(note.contains("image/png"), "{note}");
    }
}
