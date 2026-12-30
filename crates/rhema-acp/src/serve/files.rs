//! Prompt file blocks: the `resource_link` and `resource` content
//! blocks a client may send beside text and images.
//!
//! A link names a path on this machine, the same one the agent's tools
//! read; a resource carries bytes. The shape both protocol versions
//! spell is folded into one [`FileBlock`], and folding one into a
//! prompt is [`push_file`]: an image joins the prompt's images, inline
//! text joins the prompt's text, and any other file lands in a session
//! directory under the system temp dir with its absolute path in the
//! prompt, where the model picks it up with its own tools.

use agent_client_protocol::Error;
use rhema_core::{Image, ImageMediaType};

/// The pieces of one prompt, accumulated block by block before it
/// routes.
#[derive(Debug)]
pub(crate) struct PromptInput {
    pub(crate) text: String,
    pub(crate) images: Vec<Image>,
}

impl PromptInput {
    pub(crate) fn new() -> Self {
        Self {
            text: String::new(),
            images: Vec::new(),
        }
    }

    /// Appends one line, separated from any text already gathered.
    fn push_line(&mut self, line: &str) {
        if !self.text.is_empty() {
            self.text.push('\n');
        }
        self.text.push_str(line);
    }
}

/// One file block, in the shape the v1 and v2 handlers share.
pub(crate) enum FileBlock {
    /// A `resource_link`: a URI the agent's filesystem can open.
    Link { name: String, uri: String },
    /// A `resource` whose payload is text.
    Text {
        uri: String,
        mime: Option<String>,
        text: String,
    },
    /// A `resource` whose payload is base64 bytes.
    Blob {
        uri: String,
        mime: Option<String>,
        b64: String,
    },
}

/// How much embedded text joins the prompt before the tail waits on
/// disk. A client caps its attachments well under this; the cap only
/// catches one sent by hand.
const INLINE_TEXT_CAP: usize = 512 * 1024;

/// Folds one file block into the prompt. Images ride the prompt's
/// image list, text joins its text, and the rest is staged on disk
/// with the absolute path spelled in the prompt.
pub(crate) fn push_file(
    input: &mut PromptInput,
    session: &str,
    block: FileBlock,
) -> Result<(), Error> {
    match block {
        FileBlock::Link { name, uri } => match path_from_uri(&uri) {
            Some(path) => input.push_line(&format!("`{path}`")),
            None => input.push_line(&format!("{name} at {uri}")),
        },
        FileBlock::Text { uri, mime, text } => {
            if text.len() <= INLINE_TEXT_CAP {
                let fence = fence_for(&text);
                let label = label_for(&uri, mime.as_deref());
                input.push_line(&format!("{label}\n{fence}\n{text}\n{fence}"));
            } else {
                let path = temp_copy(session, &uri, text.as_bytes())?;
                let mut head = INLINE_TEXT_CAP.min(text.len());
                while !text.is_char_boundary(head) {
                    head -= 1;
                }
                let fence = fence_for(&text[..head]);
                input.push_line(&format!(
                    "{uri}\n{fence}\n{}\n{fence}\n(truncated; the full text is at `{}`)",
                    &text[..head],
                    path.display(),
                ));
            }
        }
        FileBlock::Blob { uri, mime, b64 } => {
            // An image stays inline: the vision path already takes
            // base64. The sniff reads only the decoded head, and runs
            // when the declared mime is missing or not an image.
            if mime.as_deref().and_then(ImageMediaType::parse).is_some() {
                input.images.push(Image::new(
                    ImageMediaType::parse(mime.as_deref().unwrap_or_default())
                        .expect("the mime parsed above"),
                    b64.as_str(),
                ));
                return Ok(());
            }
            let bytes = decode_base64(&b64).ok_or_else(|| {
                Error::invalid_request().data(format!("the bytes of {uri} are not valid base64"))
            })?;
            if let Some(media_type) = ImageMediaType::sniff(&bytes) {
                input.images.push(Image::new(media_type, b64.as_str()));
                return Ok(());
            }
            let path = temp_copy(session, &uri, &bytes)?;
            input.push_line(&format!("`{}`", path.display()));
        }
    }
    Ok(())
}

/// The absolute path a `file:` URI names, percent escapes decoded;
/// `None` for any other scheme, which no tool here can open.
fn path_from_uri(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    // After the scheme comes the authority up to the next slash: empty
    // for `file:///tmp/a`, or `localhost` in the spelled-out form.
    let (authority, rest) = rest.split_once('/').unwrap_or((rest, ""));
    if !authority.is_empty() && authority != "localhost" {
        return None;
    }
    let path = format!("/{}", percent_decode(rest.split('?').next().unwrap_or("")));
    (path != "/").then_some(path)
}

/// `%XX` escapes decoded; other bytes verbatim.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Decodes standard base64; padding required, whitespace tolerated.
fn decode_base64(text: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(text.trim())
        .ok()
}

/// The file name a URI's path ends with, decoded and flattened; the
/// staging name when a copy has to happen.
fn base_name(uri: &str) -> String {
    let raw = uri.split('?').next().unwrap_or(uri);
    let raw = raw.rsplit('/').next().unwrap_or(raw);
    let name = percent_decode(raw);
    sanitize(&name, 96)
}

/// Keeps letters, digits, and `-_.`, folds the rest to `_`, so a name
/// stays one path component.
fn sanitize(text: &str, cap: usize) -> String {
    let mut out: String = text
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .take(cap)
        .collect();
    if out.is_empty() || out == "." || out == ".." {
        out = "file".to_owned();
    }
    out
}

/// Stages bytes beside the prompt: a per-session directory under the
/// system temp dir, the file name taken from the URI, `-2` `-3` on a
/// collision. Returns the absolute path the prompt spells.
fn temp_copy(session: &str, uri: &str, bytes: &[u8]) -> Result<std::path::PathBuf, Error> {
    let dir = std::env::temp_dir()
        .join("rhema-acp")
        .join(sanitize(session, 64));
    std::fs::create_dir_all(&dir).map_err(|error| {
        Error::invalid_request().data(format!("cannot stage the attachment: {error}"))
    })?;
    let base = base_name(uri);
    for n in 1u32.. {
        let name = if n == 1 {
            base.clone()
        } else {
            format!("{base}-{n}")
        };
        let path = dir.join(name);
        if path.exists() {
            continue;
        }
        std::fs::write(&path, bytes).map_err(|error| {
            Error::invalid_request().data(format!("cannot stage the attachment: {error}"))
        })?;
        return Ok(path);
    }
    unreachable!("the loop only exits through a write or an error")
}

/// The line an inline text block sits behind: the path a `file:` URI
/// names, the URI verbatim otherwise, then the mime when declared.
fn label_for(uri: &str, mime: Option<&str>) -> String {
    let place = path_from_uri(uri).unwrap_or_else(|| uri.to_owned());
    match mime {
        Some(mime) => format!("{place} ({mime}):"),
        None => format!("{place}:"),
    }
}

/// A fence longer than any backtick run in the text, so the block
/// survives content that itself contains fences.
fn fence_for(text: &str) -> String {
    let mut longest = 0usize;
    let mut run = 0usize;
    for c in text.chars() {
        if c == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    "`".repeat(longest.max(2) + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input() -> PromptInput {
        PromptInput::new()
    }

    /// 1x1 transparent PNG.
    const PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

    #[test]
    fn a_file_uri_decodes_to_its_path() {
        assert_eq!(
            path_from_uri("file:///home/u/my%20report.pdf"),
            Some("/home/u/my report.pdf".to_owned())
        );
        assert_eq!(
            path_from_uri("file://localhost/tmp/a.txt"),
            Some("/tmp/a.txt".to_owned())
        );
        assert_eq!(path_from_uri("https://x/y"), None);
    }

    #[test]
    fn a_link_spells_its_path_into_the_prompt() {
        let mut got = input();
        push_file(
            &mut got,
            "s1",
            FileBlock::Link {
                name: "trace.mp4".to_owned(),
                uri: "file:///tmp/trace.mp4".to_owned(),
            },
        )
        .unwrap();
        assert_eq!(got.text, "`/tmp/trace.mp4`");
        assert!(got.images.is_empty());
    }

    #[test]
    fn a_non_file_link_keeps_its_uri() {
        let mut got = input();
        push_file(
            &mut got,
            "s1",
            FileBlock::Link {
                name: "spec".to_owned(),
                uri: "https://example.com/spec".to_owned(),
            },
        )
        .unwrap();
        assert_eq!(got.text, "spec at https://example.com/spec");
    }

    #[test]
    fn an_image_blob_joins_the_images_without_touching_disk() {
        let mut got = input();
        push_file(
            &mut got,
            "s1",
            FileBlock::Blob {
                uri: "file:///tmp/shot.png".to_owned(),
                mime: Some("image/png".to_owned()),
                b64: PNG_B64.to_owned(),
            },
        )
        .unwrap();
        assert_eq!(got.images.len(), 1);
        assert!(got.text.is_empty());
    }

    #[test]
    fn an_undeclared_image_blob_sniffs_its_bytes() {
        let mut got = input();
        push_file(
            &mut got,
            "s1",
            FileBlock::Blob {
                uri: "file:///tmp/shot".to_owned(),
                mime: None,
                b64: PNG_B64.to_owned(),
            },
        )
        .unwrap();
        assert_eq!(got.images.len(), 1);
    }

    #[test]
    fn a_non_image_blob_stages_a_path() {
        let mut got = input();
        push_file(
            &mut got,
            "s1",
            FileBlock::Blob {
                uri: "file:///home/u/report.pdf".to_owned(),
                mime: Some("application/pdf".to_owned()),
                b64: "aGVsbG8=".to_owned(),
            },
        )
        .unwrap();
        assert!(got.images.is_empty());
        let path = got.text.trim_matches('`');
        assert!(path.ends_with("report.pdf"), "got {got:?}");
        assert_eq!(std::fs::read(path).unwrap(), b"hello");
        std::fs::remove_dir_all(std::env::temp_dir().join("rhema-acp").join("s1")).unwrap();
    }

    #[test]
    fn a_bad_base64_blob_refuses_the_prompt() {
        let mut got = input();
        let error = push_file(
            &mut got,
            "s1",
            FileBlock::Blob {
                uri: "file:///tmp/x.bin".to_owned(),
                mime: Some("application/octet-stream".to_owned()),
                b64: "not base64!!".to_owned(),
            },
        )
        .unwrap_err();
        assert!(format!("{error:?}").contains("not valid base64"));
    }

    #[test]
    fn a_small_text_resource_joins_inline() {
        let mut got = input();
        push_file(
            &mut got,
            "s1",
            FileBlock::Text {
                uri: "file:///tmp/notes.txt".to_owned(),
                mime: Some("text/plain".to_owned()),
                text: "hello\nworld".to_owned(),
            },
        )
        .unwrap();
        assert_eq!(
            got.text,
            "/tmp/notes.txt (text/plain):\n```\nhello\nworld\n```"
        );
    }

    #[test]
    fn a_fenced_text_survives_backticks_in_the_payload() {
        let mut got = input();
        push_file(
            &mut got,
            "s1",
            FileBlock::Text {
                uri: "file:///tmp/md.md".to_owned(),
                mime: None,
                text: "```\nsneaky\n```".to_owned(),
            },
        )
        .unwrap();
        assert!(got.text.contains("````\n```\nsneaky\n```\n````"));
    }

    #[test]
    fn an_oversized_text_stages_its_tail() {
        let text = "x".repeat(INLINE_TEXT_CAP + 10);
        let mut got = input();
        push_file(
            &mut got,
            "s1",
            FileBlock::Text {
                uri: "file:///tmp/big.log".to_owned(),
                mime: Some("text/plain".to_owned()),
                text: text.clone(),
            },
        )
        .unwrap();
        assert!(got.text.contains("truncated"));
        let path = got
            .text
            .lines()
            .find_map(|l| {
                l.strip_prefix("(truncated; the full text is at `")
                    .map(|s| s.trim_end_matches("`)"))
            })
            .expect("the note names the path");
        assert_eq!(std::fs::read(path).unwrap().len(), text.len());
        std::fs::remove_dir_all(std::env::temp_dir().join("rhema-acp").join("s1")).unwrap();
    }
}
