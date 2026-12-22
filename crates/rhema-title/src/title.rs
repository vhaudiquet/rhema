//! Session title generation from the first user prompt.
//!
//! Extracts the first user message from a session, generates a title
//! according to the configured [`TitleMode`], and stores it in the
//! session's `driver_state["title"]` so every frontend (TUI, desktop,
//! ACP) reads the same value.

use std::sync::{Mutex, OnceLock};

use rhema_config::TitleMode;
use rhema_core::Session;

/// Cached local title generator. Loaded lazily on first use.
static LOCAL_GENERATOR: OnceLock<Mutex<Option<crate::TitleGenerator>>> = OnceLock::new();

fn local_generator() -> &'static Mutex<Option<crate::TitleGenerator>> {
    LOCAL_GENERATOR.get_or_init(|| Mutex::new(None))
}

/// Extracts the first user message's text from a session.
fn first_user_prompt(session: &Session) -> Option<String> {
    session.history.iter().find_map(|msg| {
        if msg.role != rhema_core::message::Role::User {
            return None;
        }
        msg.content.iter().find_map(|content| match content {
            rhema_core::message::Content::Text(text) => Some(text.clone()),
            _ => None,
        })
    })
}

/// Generates and stores a title for a session based on the configured mode.
///
/// Call this after the first user message is added to the session.
/// The title is stored in `session.driver_state["title"]`.
///
/// No-op if the session already has a title, has no user messages, or
/// the mode is [`TitleMode::None`].
pub fn generate_and_store_title(session: &mut Session, mode: TitleMode) {
    // Already has a title?
    if session
        .driver_state
        .get("title")
        .and_then(|v| v.as_str())
        .is_some()
    {
        return;
    }

    let Some(prompt) = first_user_prompt(session) else {
        return;
    };

    let title = match mode {
        TitleMode::None => return,
        TitleMode::Local => generate_local(&prompt),
    };

    if let Some(title) = title {
        if session.driver_state.is_null() {
            session.driver_state = serde_json::json!({});
        }
        session.driver_state["title"] = serde_json::Value::String(title);
    }
}

/// Generates a title using the local T5 model.
fn generate_local(prompt: &str) -> Option<String> {
    let mut guard = local_generator().lock().ok()?;

    // Lazy-load the model on first use
    if guard.is_none() {
        if let Err(e) = crate::ensure_model() {
            eprintln!("rhema: title model download failed: {e}");
            return None;
        }
        match crate::TitleGenerator::from_default_path() {
            Ok(generator) => *guard = Some(generator),
            Err(e) => {
                eprintln!("rhema: title model load failed: {e}");
                return None;
            }
        }
    }

    match guard.as_mut() {
        Some(generator) => generator.generate(prompt).ok(),
        None => None,
    }
}
