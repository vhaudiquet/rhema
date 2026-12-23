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

/// Beam search width (matches the training script's num_beams=4).
const NUM_BEAMS: usize = 4;

/// Prevent repeating n-grams of this size (matches training's no_repeat_ngram_size=3).
const NO_REPEAT_NGRAM_SIZE: usize = 3;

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
        let config_bytes =
            std::fs::read(&config_path).map_err(|e| Error::ModelLoad(format!("config: {e}")))?;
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
            VarBuilder::from_mmaped_safetensors(&[model_path], DType::F32, &device)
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

        // Fix blending hallucination: "Strata.cpp" when prompt mentions
        // "Strata" and "llama.cpp" separately. If the title contains a dot
        // joining two words that both appear separately in the prompt,
        // keep only the first word.
        let title = fix_blending_hallucination(&title, prompt);

        // Validate
        self.validate(&title)?;

        Ok(title)
    }

    /// Beam search autoregressive decoding with repetition penalty and
    /// no-repeat-ngram, matching the training script's generation params.
    fn decode_greedy(&mut self, encoder_output: &Tensor) -> Result<String, Error> {
        // Each hypothesis: (token_ids, log_probability, finished)
        let mut beams: Vec<(Vec<u32>, f32, bool)> = vec![
            (vec![self.decoder_start_token_id], 0.0, false);
            NUM_BEAMS
        ];

        for _ in 0..MAX_OUTPUT_TOKENS {
            let mut candidates: Vec<(Vec<u32>, f32, bool)> = Vec::new();

            for (ids, log_prob, finished) in &beams {
                if *finished {
                    candidates.push((ids.clone(), *log_prob, true));
                    continue;
                }

                let decoder_tensor =
                    Tensor::new(ids.as_slice(), &self.device)?.unsqueeze(0)?;
                let logits = self
                    .model
                    .decode(&decoder_tensor, encoder_output)
                    .map_err(|e| Error::Inference(e.to_string()))?;
                let logits = logits.squeeze(0)?;
                let logits_vec: Vec<f32> = logits.to_vec1()?;

                // Apply repetition penalty to raw logits (matches HuggingFace:
                // positive logits are divided by penalty, negative multiplied)
                let mut penalized_logits = logits_vec.clone();
                for &prev_id in ids.iter() {
                    let idx = prev_id as usize;
                    if idx < penalized_logits.len() {
                        if penalized_logits[idx] > 0.0 {
                            penalized_logits[idx] /= REPETITION_PENALTY;
                        } else {
                            penalized_logits[idx] *= REPETITION_PENALTY;
                        }
                    }
                }

                // Apply no-repeat-ngram on raw logits
                if ids.len() >= NO_REPEAT_NGRAM_SIZE - 1 {
                    let n = NO_REPEAT_NGRAM_SIZE - 1;
                    let prefix: Vec<u32> = ids[ids.len() - n..].to_vec();
                    for i in 0..ids.len().saturating_sub(n) {
                        if ids[i..i + n] == prefix[..] {
                            let blocked = ids[i + n];
                            let idx = blocked as usize;
                            if idx < penalized_logits.len() {
                                penalized_logits[idx] = f32::NEG_INFINITY;
                            }
                        }
                    }
                }

                // Convert penalized logits to log-probabilities
                let max_logit = penalized_logits.iter().cloned().fold(f32::NEG_INFINITY, f32::max);
                let sum_exp: f32 = penalized_logits.iter().map(|v| (v - max_logit).exp()).sum();
                let log_probs: Vec<f32> = penalized_logits
                    .iter()
                    .map(|v| v - max_logit - sum_exp.ln())
                    .collect();

                // Take top NUM_BEAMS tokens by log-prob
                let mut indexed: Vec<(usize, f32)> =
                    log_probs.iter().enumerate().map(|(i, &v)| (i, v)).collect();
                indexed.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

                for &(token_id, lp) in indexed.iter().take(NUM_BEAMS) {
                    let mut new_ids = ids.clone();
                    new_ids.push(token_id as u32);
                    let new_log_prob = log_prob + lp;
                    let is_finished = token_id as u32 == self.eos_token_id;
                    candidates.push((new_ids, new_log_prob, is_finished));
                }
            }

            // Keep top NUM_BEAMS candidates by length-normalized log probability.
            // Matches HuggingFace: score = log_prob / ((5 + len) / 6) ^ length_penalty
            // with length_penalty=1.0 (the default).
            candidates.sort_by(|a, b| {
                let score_a = a.1 / ((5.0 + a.0.len() as f32) / 6.0);
                let score_b = b.1 / ((5.0 + b.0.len() as f32) / 6.0);
                score_b.partial_cmp(&score_a).unwrap_or(std::cmp::Ordering::Equal)
            });
            candidates.truncate(NUM_BEAMS);
            beams = candidates;

            // All beams finished?
            if beams.iter().all(|(_, _, finished)| *finished) {
                break;
            }
        }

        // Pick the best finished beam (or best overall if none finished)
        let length_norm = |ids: &Vec<u32>, log_prob: f32| -> f32 {
            log_prob / ((5.0 + ids.len() as f32) / 6.0)
        };
        let best = beams
            .iter()
            .filter(|(_, _, finished)| *finished)
            .max_by(|a, b| {
                length_norm(&a.0, a.1)
                    .partial_cmp(&length_norm(&b.0, b.1))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .or_else(|| {
                beams.iter().max_by(|a, b| {
                    length_norm(&a.0, a.1)
                        .partial_cmp(&length_norm(&b.0, b.1))
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
            })
            .map(|(ids, _, _)| ids.clone())
            .unwrap_or_else(|| vec![self.decoder_start_token_id]);

        // Decode tokens to string (skip the start token, stop at EOS)
        let tokens: Vec<u32> = best
            .iter()
            .skip(1)
            .take_while(|&&id| id != self.eos_token_id)
            .cloned()
            .collect();

        let title = self
            .tokenizer
            .decode(&tokens, true)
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
/// Fix blending hallucination: small models sometimes merge two words
/// from the prompt into a single dotted token (e.g. "Strata.cpp" when
/// the prompt mentions "Strata" and "llama.cpp" separately).
///
/// If the title contains `A.B` where both A and B appear as separate
/// words in the prompt, and `A.B` itself does not appear in the prompt,
/// keep only A.
fn fix_blending_hallucination(title: &str, prompt: &str) -> String {
    let prompt_lower = prompt.to_lowercase();

    // Check each dot-separated segment
    let parts: Vec<&str> = title.split('.').collect();
    if parts.len() != 2 {
        return title.to_string();
    }

    let first = parts[0].trim();
    let second = parts[1].trim();

    // Both parts must be non-empty and word-like
    if first.is_empty() || second.is_empty() {
        return title.to_string();
    }
    if !first.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_')
        || !second.chars().all(|c| c.is_alphanumeric() || c == '-' || c == '_')
    {
        return title.to_string();
    }

    let first_lower = first.to_lowercase();
    let second_lower = second.to_lowercase();
    let combined_lower = title.to_lowercase();

    // The combined form must NOT appear in the prompt (otherwise it's legitimate)
    if prompt_lower.contains(&combined_lower) {
        return title.to_string();
    }

    // Both parts must appear as separate words in the prompt
    let first_in_prompt = prompt_lower.contains(&first_lower);
    let second_in_prompt = prompt_lower.contains(&second_lower);

    // The second part should look like a tech suffix or separate word
    // (e.g. "cpp", "js", "rs", "py" or a capitalized word)
    let second_is_suffix = second.len() <= 4 && second.chars().all(|c| c.is_ascii_lowercase());
    let second_is_word = second.chars().next().is_some_and(|c| c.is_ascii_uppercase());

    if first_in_prompt && second_in_prompt && (second_is_suffix || second_is_word) {
        // Keep only the first part
        return first.to_string();
    }

    title.to_string()
}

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
                let has_earlier_dot = chars[..n - 1].contains(&'.');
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
    if let Some(first) = s.chars().next()
        && first.is_ascii_lowercase()
    {
        let upper = first.to_ascii_uppercase();
        s = format!("{}{}", upper, &s[first.len_utf8()..]);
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
