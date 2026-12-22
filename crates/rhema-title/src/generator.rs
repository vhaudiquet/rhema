//! Title generation using a fine-tuned T5-efficient-tiny model via candle.
//!
//! The model is loaded from disk at runtime, not embedded in the binary.
//! Default path: `~/.cache/rhema/models/title-generator/`

use std::path::{Path, PathBuf};
use std::sync::Arc;

use candle_core::{DType, Device, Tensor};
use candle_nn::VarBuilder;
use candle_transformers::models::t5::{Config, T5ForConditionalGeneration};
use tokenizers::Tokenizer;

use crate::Error;

/// Maximum input tokens (prompts are truncated to this).
const MAX_INPUT_TOKENS: usize = 128;

/// Maximum output tokens (titles are short).
const MAX_OUTPUT_TOKENS: usize = 32;

/// Repetition penalty to discourage loop outputs.
const REPETITION_PENALTY: f32 = 1.3;

/// Maximum title length in characters.
const MAX_TITLE_CHARS: usize = 80;

/// Default model directory name under the cache.
pub const MODEL_DIR_NAME: &str = "title-generator";

/// Returns the default model cache directory.
///
/// Path: `$XDG_CACHE_HOME/rhema/models/title-generator/` or
/// `~/.cache/rhema/models/title-generator/` when XDG is unset.
pub fn default_model_dir() -> PathBuf {
    let cache = std::env::var("XDG_CACHE_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("HOME")
                .ok()
                .map(|h| PathBuf::from(h).join(".cache"))
        })
        .unwrap_or_else(|| PathBuf::from(".cache"));
    cache.join("rhema").join("models").join(MODEL_DIR_NAME)
}

/// Generates session titles from opening prompts.
///
/// The model is loaded once on construction and kept in memory.
/// Each call to [`generate`](Self::generate) runs inference on CPU.
///
/// Since candle's T5 uses KV cache and requires `&mut` for inference,
/// this type is not `Sync`. Wrap in a `Mutex` if sharing across threads.
pub struct TitleGenerator {
    model: T5ForConditionalGeneration,
    tokenizer: Arc<Tokenizer>,
    device: Device,
    eos_token_id: u32,
    pad_token_id: u32,
    decoder_start_token_id: u32,
}

impl TitleGenerator {
    /// Creates a new title generator from the default cache path.
    ///
    /// Returns [`Error::ModelNotFound`] if the model files don't exist.
    /// Use [`ensure_model`](crate::ensure_model) first to download them.
    pub fn from_default_path() -> Result<Self, Error> {
        Self::from_path(&default_model_dir())
    }

    /// Creates a new title generator from a specific directory.
    ///
    /// The directory must contain: `model.safetensors`, `tokenizer.json`,
    /// and `config.json`.
    pub fn from_path(dir: &Path) -> Result<Self, Error> {
        let model_path = dir.join("model.safetensors");
        let tokenizer_path = dir.join("tokenizer.json");
        let config_path = dir.join("config.json");

        if !model_path.exists() || !tokenizer_path.exists() || !config_path.exists() {
            return Err(Error::ModelNotFound(dir.display().to_string()));
        }

        let device = Device::Cpu;

        // Parse config
        let config_bytes = std::fs::read(&config_path)
            .map_err(|e| Error::ModelLoad(format!("config: {e}")))?;
        let config: Config = serde_json::from_slice(&config_bytes)
            .map_err(|e| Error::ModelLoad(format!("config parse: {e}")))?;

        let eos_token_id = config.eos_token_id as u32;
        let pad_token_id = config.pad_token_id as u32;
        let decoder_start_token_id = config.decoder_start_token_id.unwrap_or(0) as u32;

        // Load tokenizer
        let tokenizer_bytes = std::fs::read(&tokenizer_path)
            .map_err(|e| Error::ModelLoad(format!("tokenizer read: {e}")))?;
        let tokenizer = Tokenizer::from_bytes(&tokenizer_bytes)
            .map_err(|e| Error::ModelLoad(format!("tokenizer: {e}")))?;
        let tokenizer = Arc::new(tokenizer);

        // Load model weights — mmap for fast loading, upcast F16→F32
        let vb = unsafe {
            VarBuilder::from_mmaped_safetensors(
                &[model_path],
                DType::F32,
                &device,
            )
            .map_err(|e| Error::ModelLoad(format!("safetensors: {e}")))?
        };

        let model = T5ForConditionalGeneration::load(vb, &config)
            .map_err(|e| Error::ModelLoad(format!("model: {e}")))?;

        Ok(Self {
            model,
            tokenizer,
            device,
            eos_token_id,
            pad_token_id,
            decoder_start_token_id,
        })
    }

    /// Generates a title from an opening prompt.
    ///
    /// The prompt is truncated to 128 tokens. The output is cleaned up
    /// (capitalized, dangling quotes/brackets removed) and validated.
    pub fn generate(&mut self, prompt: &str) -> Result<String, Error> {
        // Clear KV cache from any previous generation
        self.model.clear_kv_cache();

        // Prepend the task prefix the model was fine-tuned with
        let input = format!("generate title: {prompt}");

        // Tokenize
        let encoding = self
            .tokenizer
            .encode(input.as_str(), true)
            .map_err(|e| Error::Tokenize(e.to_string()))?;

        let mut ids: Vec<u32> = encoding.get_ids().to_vec();
        if ids.len() > MAX_INPUT_TOKENS {
            ids.truncate(MAX_INPUT_TOKENS);
        }

        let input_tensor = Tensor::new(ids.as_slice(), &self.device)?.unsqueeze(0)?;

        // Encode
        let encoder_output = self
            .model
            .encode(&input_tensor)
            .map_err(|e| Error::Inference(e.to_string()))?;

        // Decode autoregressively with repetition penalty
        let raw_title = self.decode_greedy(&encoder_output)?;

        // Clean up the output
        let title = cleanup_title(&raw_title);

        // Validate
        self.validate(&title)?;

        Ok(title)
    }

    /// Greedy autoregressive decoding with repetition penalty.
    fn decode_greedy(&mut self, encoder_output: &Tensor) -> Result<String, Error> {
        let mut decoder_ids: Vec<u32> = vec![self.decoder_start_token_id];

        for _ in 0..MAX_OUTPUT_TOKENS {
            let decoder_tensor =
                Tensor::new(decoder_ids.as_slice(), &self.device)?.unsqueeze(0)?;

            // decode() returns logits for the last token only: [batch, vocab_size]
            let logits = self
                .model
                .decode(&decoder_tensor, encoder_output)
                .map_err(|e| Error::Inference(e.to_string()))?;

            // Squeeze batch dimension: [vocab_size]
            let logits = logits.squeeze(0)?;
            let logits_vec: Vec<f32> = logits.to_vec1()?;

            // Apply repetition penalty
            let mut penalized = logits_vec.clone();
            for &prev_id in decoder_ids.iter() {
                let idx = prev_id as usize;
                if idx < penalized.len() {
                    if penalized[idx] > 0.0 {
                        penalized[idx] /= REPETITION_PENALTY;
                    } else {
                        penalized[idx] *= REPETITION_PENALTY;
                    }
                }
            }

            // Greedy: pick argmax
            let next_id = penalized
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
                .map(|(i, _)| i as u32)
                .unwrap_or(self.pad_token_id);

            // Check for EOS
            if next_id == self.eos_token_id {
                break;
            }

            decoder_ids.push(next_id);
        }

        // Decode tokens to string (skip the start token)
        let title = self
            .tokenizer
            .decode(&decoder_ids[1..], true)
            .map_err(|e| Error::Decode(e.to_string()))?;

        Ok(title)
    }

    /// Validates a generated title.
    fn validate(&self, title: &str) -> Result<(), Error> {
        let trimmed = title.trim();

        if trimmed.is_empty() {
            return Err(Error::InvalidTitle("empty title".into()));
        }

        if trimmed.len() > MAX_TITLE_CHARS {
            return Err(Error::InvalidTitle(format!(
                "too long: {} chars",
                trimmed.len()
            )));
        }

        // Check for excessive repetition (same word 3+ times)
        let words: Vec<&str> = trimmed.split_whitespace().collect();
        for word in &words {
            let count = words.iter().filter(|w| *w == word).count();
            if count >= 3 && word.len() > 2 {
                return Err(Error::InvalidTitle(format!(
                    "repetitive: '{word}' x{count}"
                )));
            }
        }

        Ok(())
    }
}

/// Cleans up a raw model output into a presentable title.
///
/// - Trims whitespace
/// - Removes dangling unmatched quotes (`"`, `'`) at start/end
/// - Removes dangling unmatched brackets (`(`, `)`, `[`, `]`) at start/end
/// - Capitalizes the first letter
/// - Strips trailing sentence punctuation (`.`, `?`, `!`)
fn cleanup_title(raw: &str) -> String {
    let mut s = raw.trim().to_string();

    if s.is_empty() {
        return s;
    }

    // Fixpoint loop: keep cleaning until no more changes
    loop {
        let before = s.clone();

        // --- Dangling quotes at boundaries ---
        for q in ['"', '\'', '`'] {
            // Leading dangling quote (appears exactly once, at start)
            if s.starts_with(q) && s.matches(q).count() == 1 {
                s = s[q.len_utf8()..].trim_start().to_string();
            }
            // Trailing dangling quote (appears exactly once, at end)
            if s.ends_with(q) && s.matches(q).count() == 1 {
                s = s[..s.len() - q.len_utf8()].trim_end().to_string();
            }
        }

        // --- Dangling brackets at boundaries ---
        for (open, close) in [('(', ')'), ('[', ']'), ('{', '}')] {
            // Leading open bracket with no matching close
            if s.starts_with(open) && !s.contains(close) {
                s = s[open.len_utf8()..].trim_start().to_string();
            }
            // Trailing close bracket with no matching open
            if s.ends_with(close) && !s.contains(open) {
                s = s[..s.len() - close.len_utf8()].trim_end().to_string();
            }
        }

        // --- Trailing sentence punctuation ---
        while s.ends_with('.')
            || s.ends_with('?')
            || s.ends_with('!')
            || s.ends_with(',')
            || s.ends_with(';')
            || s.ends_with(':')
        {
            let chars: Vec<char> = s.chars().collect();
            let n = chars.len();

            if s.ends_with('.') && n >= 2 && chars[n - 2].is_ascii_digit() {
                // Dot after a digit — check if it's a version number pattern
                let has_earlier_dot = chars[..n - 1].iter().any(|&c| c == '.');
                if !has_earlier_dot {
                    // Single digit followed by dot at end — keep (could be version)
                    break;
                }
            }

            s.pop();
            s = s.trim_end().to_string();
        }

        if s == before {
            break;
        }
    }

    // Capitalize first letter
    if let Some(first) = s.chars().next() {
        if first.is_ascii_lowercase() {
            let upper = first.to_ascii_uppercase();
            s = format!("{}{}", upper, &s[first.len_utf8()..]);
        }
    }

    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cleanup_capitalize() {
        assert_eq!(cleanup_title("dark mode"), "Dark mode");
        assert_eq!(cleanup_title("tag 0.6.5"), "Tag 0.6.5");
    }

    #[test]
    fn test_cleanup_dangling_quotes() {
        assert_eq!(cleanup_title(r#"rhema update""#), "Rhema update");
        assert_eq!(cleanup_title(r#""rhema update"#), "Rhema update");
        assert_eq!(cleanup_title("'hello'"), "'hello'");
    }

    #[test]
    fn test_cleanup_dangling_brackets() {
        assert_eq!(cleanup_title("(fix"), "Fix");
        assert_eq!(cleanup_title("fix)"), "Fix");
        assert_eq!(cleanup_title("fix (wip) done"), "Fix (wip) done");
    }

    #[test]
    fn test_cleanup_trailing_punctuation() {
        assert_eq!(cleanup_title("dark mode."), "Dark mode");
        assert_eq!(cleanup_title("dark mode?"), "Dark mode");
        assert_eq!(cleanup_title("tag 0.6.5."), "Tag 0.6.5");
    }

    #[test]
    fn test_default_model_dir() {
        let dir = default_model_dir();
        assert!(dir.ends_with("rhema/models/title-generator"));
    }
}
