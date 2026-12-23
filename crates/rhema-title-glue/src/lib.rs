//! Glue between `rhema-title-generator` (pure model inference) and the
//! rhema session store.
//!
//! Extracts the first user prompt, generates a title according to the
//! configured [`TitleMode`], and stores it in `session.driver_state["title"]`.
//!
//! Both the TUI (`rhema-code`) and the ACP server (`rhema-acp`) call
//! [`generate_and_store_title`].

use std::sync::{Mutex, OnceLock};

use rhema_config::TitleMode;
use rhema_core::Session;

/// Cached local title generator. Loaded lazily on first use.
static LOCAL_GENERATOR: OnceLock<Mutex<Option<rhema_title_generator::TitleGenerator>>> =
    OnceLock::new();

fn local_generator() -> &'static Mutex<Option<rhema_title_generator::TitleGenerator>> {
    LOCAL_GENERATOR.get_or_init(|| Mutex::new(None))
}

/// Generates and stores a title for a session based on the configured mode.
///
/// Call this with the first user prompt, before or after the message is
/// added to history. The title is stored in `session.driver_state["title"]`.
///
/// No-op if the session already has a title or the mode is [`TitleMode::None`].
pub fn generate_and_store_title(session: &mut Session, mode: TitleMode, prompt: &str) {
    // Already has a title?
    if session
        .driver_state
        .get("title")
        .and_then(|v| v.as_str())
        .is_some()
    {
        return;
    }

    let title = match mode {
        TitleMode::None => return,
        TitleMode::Local => generate_local(prompt),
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
        if let Err(e) = rhema_title_generator::ensure_model() {
            eprintln!("rhema: title model download failed: {e}");
            return None;
        }
        match rhema_title_generator::TitleGenerator::from_default_path() {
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
