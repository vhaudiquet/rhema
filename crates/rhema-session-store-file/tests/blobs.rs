//! Pixels live beside the session file, not inside it.

use std::fs;

use rhema_core::blob::BlobStore;
use rhema_core::tool::ToolResult;
use rhema_core::{Content, Image, ImageMediaType, Message, Role, Session};
use rhema_session_store_file::{DirBlobs, PathStore, blob_dir_for};

/// Bytes that look like a screenshot: big enough to leave the message,
/// and identifiable so a round trip can compare them.
fn screenshot(bytes: usize, seed: u8) -> Vec<u8> {
    (0..bytes)
        .map(|index| seed.wrapping_add((index % 251) as u8))
        .collect()
}

fn base64(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// The first image block of a message.
fn image_of(message: &Message) -> &Image {
    message
        .content
        .iter()
        .find_map(|block| match block {
            Content::Image(image) => Some(image),
            _ => None,
        })
        .expect("an image block")
}

fn session_with(image: Image, small: Image) -> Session {
    Session {
        history: vec![
            Message::text_with_images(Role::User, "look at this", vec![image]),
            Message {
                annotations: Default::default(),
                role: Role::Tool,
                content: vec![Content::ToolResult(ToolResult {
                    id: "call_1".into(),
                    content: "the screenshot".into(),
                    is_error: false,
                    code: None,
                    images: vec![small],
                })],
            },
            Message::text(Role::Assistant, "I see it"),
        ],
        ..Session::default()
    }
}

#[test]
fn saving_moves_screenshots_beside_the_file_and_loading_finds_them() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.json");
    let pixels = screenshot(200_000, 7);
    let encoded = base64(&pixels);
    let session = session_with(
        Image::new(ImageMediaType::Png, encoded.as_str()),
        Image::new(ImageMediaType::Png, "aGk="),
    );

    let store = PathStore::new(&path);
    store.save(&session).unwrap();

    // The big one left the file; the small one stayed a message.
    let written = fs::read_to_string(&path).unwrap();
    assert!(
        !written.contains(&encoded),
        "the screenshot is still inline"
    );
    assert!(written.contains("\"blob\""), "the message names its blob");
    assert!(
        written.contains("aGk="),
        "a small image stays inline: {written}"
    );

    // One content-addressed file, raw, named by its digest.
    let blobs = blob_dir_for(&path);
    let names: Vec<String> = fs::read_dir(&blobs)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), 1, "{names:?}");
    let digest = blake3::hash(&pixels).to_hex().to_string();
    assert_eq!(names[0], digest);
    assert_eq!(fs::read(blobs.join(&digest)).unwrap(), pixels);

    // And the reload gives the same conversation back, pixels included.
    let loaded = store.load().unwrap().unwrap();
    let image = image_of(&loaded.history[0]);
    assert!(image.is_blob(), "a reloaded screenshot is a reference");
    assert_eq!(image.byte_len(), pixels.len() as u64);
    assert_eq!(&*image.base64().unwrap(), encoded);

    let Content::ToolResult(result) = &loaded.history[1].content[0] else {
        panic!("the tool result kept its image");
    };
    assert_eq!(result.images[0].inline_data(), Some("aGk="));
}

#[test]
fn a_blob_the_store_lost_degrades_to_a_note() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.json");
    let pixels = screenshot(50_000, 3);
    let session = session_with(
        Image::new(ImageMediaType::Png, base64(&pixels)),
        Image::new(ImageMediaType::Png, "aGk="),
    );
    let store = PathStore::new(&path);
    store.save(&session).unwrap();
    fs::remove_dir_all(blob_dir_for(&path)).unwrap();

    let loaded = store.load().unwrap().unwrap();
    let note = loaded.history[0]
        .content
        .iter()
        .find_map(|block| match block {
            Content::Text(text) if text.contains("missing") => Some(text.clone()),
            _ => None,
        })
        .expect("a note standing in for the image");
    assert!(note.contains("image/png"), "{note}");
    assert!(
        loaded.history[0]
            .content
            .iter()
            .all(|block| !matches!(block, Content::Image(_))),
        "the dangling reference is gone"
    );
    // The conversation itself is intact.
    assert_eq!(loaded.history.len(), 3);
    assert_eq!(loaded.history[2], session.history[2]);
}

#[test]
fn storing_the_same_screenshot_twice_writes_one_file() {
    let dir = tempfile::tempdir().unwrap();
    let store = DirBlobs::at(dir.path().join("blobs"));
    let pixels = screenshot(10_000, 11);
    let (first, len) = store.put(&pixels, ImageMediaType::Png).unwrap();
    let (second, _) = store.put(&pixels, ImageMediaType::Png).unwrap();
    assert_eq!(first, second);
    assert_eq!(len, pixels.len() as u64);
    assert_eq!(fs::read_dir(dir.path().join("blobs")).unwrap().count(), 1);
    assert_eq!(&*store.read(&first, len).unwrap(), pixels.as_slice());
}
