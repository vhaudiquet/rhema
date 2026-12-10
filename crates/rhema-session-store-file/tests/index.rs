//! The picker's index: a listing parses a session once, not every time.

use std::fs;
use std::io::Write;

use rhema_core::{Image, ImageMediaType, Message, Role, Session};
use rhema_session_store::{SessionId, SessionStore};
use rhema_session_store_file::{FileStore, blob_dir_for};

fn session_with_prompt(prompt: &str) -> Session {
    Session {
        history: vec![Message::text(Role::User, prompt)],
        ..Session::default()
    }
}

fn id(raw: &str) -> SessionId {
    SessionId::new(raw).unwrap()
}

#[test]
fn a_listing_answers_from_the_index_while_the_file_is_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::new(dir.path());
    let id = id("0001700000000000-00");
    store.save(&id, &session_with_prompt("hello")).unwrap();

    let meta = fs::metadata(store.path_for(&id)).unwrap();
    let listed = store.list().unwrap();
    assert_eq!(listed[0].opening_prompt.as_deref(), Some("hello"));

    // The same size, the same mtime, a body that could never parse: an
    // index hit answers with the prompt it recorded, and only an index
    // hit can.
    let body = vec![b'x'; meta.len() as usize];
    fs::write(store.path_for(&id), &body).unwrap();
    let file = fs::OpenOptions::new()
        .write(true)
        .open(store.path_for(&id))
        .unwrap();
    file.set_modified(meta.modified().unwrap()).unwrap();
    drop(file);
    let listed = store.list().unwrap();
    assert_eq!(listed[0].opening_prompt.as_deref(), Some("hello"));
    assert_eq!(listed[0].bytes, meta.len());

    // One byte more is a different file: the entry is stale, the parse
    // runs, and the corruption shows as a row with no prompt.
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(store.path_for(&id))
        .unwrap();
    file.write_all(b"!").unwrap();
    drop(file);
    let listed = store.list().unwrap();
    assert_eq!(listed[0].opening_prompt, None);
}

#[test]
fn deleting_a_session_drops_its_row_from_the_index() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::new(dir.path());
    let id = id("0001700000000000-00");
    store.save(&id, &session_with_prompt("hello")).unwrap();
    store.list().unwrap();
    assert!(store.delete(&id).unwrap());
    let index = fs::read_to_string(dir.path().join(".index.json")).unwrap();
    assert!(!index.contains(id.as_str()), "{index}");
    assert!(store.list().unwrap().is_empty());
}

#[test]
fn listing_compacts_a_session_written_before_blobs() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::new(dir.path());
    let id = id("0001700000000000-00");
    let pixels = vec![7u8; 200_000];
    let encoded = {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(&pixels)
    };
    let session = Session {
        history: vec![Message::text_with_images(
            Role::User,
            "look",
            vec![Image::new(ImageMediaType::Png, encoded.as_str())],
        )],
        ..Session::default()
    };
    // The old shape: bare JSON, pixels inline, no blob directory.
    let legacy =
        rhema_core::blob::with_store(None, || serde_json::to_string_pretty(&session).unwrap());
    fs::write(store.path_for(&id), &legacy).unwrap();
    let before = fs::metadata(store.path_for(&id)).unwrap().len();

    let listed = store.list().unwrap();
    assert_eq!(listed[0].opening_prompt.as_deref(), Some("look"));
    let after = fs::metadata(store.path_for(&id)).unwrap().len();
    assert!(after < before / 4, "compacted: {before} -> {after}");
    assert_eq!(listed[0].bytes, after);
    assert_eq!(
        fs::read_dir(blob_dir_for(&store.path_for(&id)))
            .unwrap()
            .count(),
        1,
        "the pixels moved beside the file"
    );

    // And the compacted file still loads with its image.
    let loaded = store.load(&id).unwrap().unwrap();
    let image = loaded.history[0]
        .content
        .iter()
        .find_map(|block| match block {
            rhema_core::Content::Image(image) => Some(image),
            _ => None,
        })
        .unwrap();
    assert!(image.is_blob());
    assert_eq!(&*image.base64().unwrap(), encoded);
}

#[test]
fn a_listing_after_a_save_sees_the_saved_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileStore::new(dir.path());
    let id = id("0001700000000000-00");
    store.save(&id, &session_with_prompt("first")).unwrap();
    assert_eq!(
        store.list().unwrap()[0].opening_prompt.as_deref(),
        Some("first")
    );
    // Rewritten in place, same id: the entry follows the new content.
    // A save within the same millisecond would keep the old mtime.
    std::thread::sleep(std::time::Duration::from_millis(10));
    store.save(&id, &session_with_prompt("second")).unwrap();
    assert_eq!(
        store.list().unwrap()[0].opening_prompt.as_deref(),
        Some("second")
    );
}
