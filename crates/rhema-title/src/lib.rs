//! `rhema-title` — local session title generation.
//!
//! Generates concise session titles from opening prompts using a
//! fine-tuned T5-efficient-tiny model (15.5M params). Runs entirely
//! offline via candle — no network needed at inference time.
//!
//! The model is loaded from `~/.cache/rhema/models/title-generator/`
//! at runtime, not embedded in the binary. Use [`ensure_model`]
//! to download it on first use (requires the `download` feature).
//!
//! # Usage
//!
//! ```no_run
//! use rhema_title::TitleGenerator;
//!
//! // Load from the default cache path (must exist)
//! let mut generator = TitleGenerator::from_default_path()?;
//! let title = generator.generate("can we bump bash-intent-filter to 0.1.2?")?;
//! # Ok::<(), rhema_title::Error>(())
//! ```

mod error;
mod generator;
mod download;
mod title;

pub use error::Error;
pub use generator::{default_model_dir, TitleGenerator, MODEL_DIR_NAME};
pub use download::{ensure_model, model_cache_dir, DIST_BASE, MANIFEST_PATH};
pub use title::generate_and_store_title;
