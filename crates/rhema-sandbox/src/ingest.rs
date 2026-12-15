//! The seed request's streaming ingest.
//!
//! The wire's seed body is one flat JSON envelope
//! (`{"git": …}` or `{"tarball_base64": …, "tarball_name": …}`),
//! and the tarball's value can be gigabytes. [`ingest_seed`] reads
//! the body as a stream: every field but the tarball is a bounded
//! string, and the tarball decodes into a stage file as it arrives,
//! so the receiving side's memory stays flat in the seed's size.
//! Bodies framed with a length and bodies framed by chunks arrive
//! through the same stream — an older client's whole-body request
//! and a streaming client's chunked one are indistinguishable here,
//! which is the point.

use crate::SandboxError;
use bytes::Bytes;
use futures_core::Stream;
use std::path::PathBuf;

/// The cap on any one bounded field's bytes. Honest bodies carry
/// short URLs, short names, and nothing else; a value over this is a
/// malformed body, refused before it buffers.
const FIELD_CAP: usize = 16 * 1024;

/// What a seed body said, with the tarball already on disk.
pub enum SeedIngest {
    /// `git clone <url> .` into the workspace root.
    Git(String),
    /// The tarball staged at `tar_gz`, to unpack at the workspace
    /// root. The file is the caller's to remove.
    Tarball {
        /// The body's `tarball_name`, or the default. Diagnostics
        /// only: the unpack lands at the root whatever it says.
        name: String,
        /// The staged tarball.
        tar_gz: PathBuf,
    },
}

/// The decode engine: standard alphabet, and the padding checked
/// loosely — the interior of a streamed value carries none, the tail
/// does.
fn decode_engine() -> base64::engine::GeneralPurpose {
    use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
    GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
    )
}

/// The body's byte-level reader. One [`Reader::feed`] per chunk, one
/// [`Reader::finish`] at the end of the stream.
struct Reader<'a> {
    /// Where the tarball stages.
    stage_dir: &'a std::path::Path,
    /// The parse position.
    state: State,
    /// The key now awaiting its value.
    key: Key,
    /// A bounded string's accumulation.
    small: Vec<u8>,
    /// Inside a string, whether the last byte was a backslash.
    escaped: bool,
    /// Base64 chars left over from earlier chunks, fewer than four.
    carry: Vec<u8>,
    /// The stage file, opened when the tarball's value starts.
    stage: Option<(std::io::BufWriter<std::fs::File>, PathBuf)>,
    /// The envelope's fields, as they land.
    git: Option<String>,
    name: Option<String>,
    /// Whitespace after the closing brace, counted so a runaway body
    /// stops at the cap.
    tail: usize,
}

#[derive(PartialEq)]
enum State {
    /// Before the opening brace.
    Open,
    /// Between tokens, whitespace expected next.
    Gap,
    /// Inside a key's quoted string.
    Key,
    /// After a key's closing quote, awaiting the colon.
    Colon,
    /// After the colon, awaiting the value's opening quote.
    Quote,
    /// Inside a bounded value's quoted string.
    Small,
    /// Inside the tarball's quoted string, decoding to the stage file.
    Big,
    /// After the closing brace.
    Done,
}

#[derive(PartialEq, Clone, Copy)]
enum Key {
    Git,
    Name,
    Base64,
    Other,
}

impl<'a> Reader<'a> {
    fn new(stage_dir: &'a std::path::Path) -> Self {
        Self {
            stage_dir,
            state: State::Open,
            key: Key::Other,
            small: Vec::new(),
            escaped: false,
            carry: Vec::new(),
            stage: None,
            git: None,
            name: None,
            tail: 0,
        }
    }

    fn feed(&mut self, chunk: &[u8]) -> Result<(), SandboxError> {
        let mut rest = chunk;
        while !rest.is_empty() {
            let byte = rest[0];
            rest = &rest[1..];
            self.byte(byte)?;
        }
        Ok(())
    }

    fn byte(&mut self, byte: u8) -> Result<(), SandboxError> {
        match self.state {
            State::Open => {
                if byte == b'{' {
                    self.state = State::Gap;
                } else if !byte.is_ascii_whitespace() {
                    return Err(self.refused(byte, "the body must open with {"));
                }
            }
            State::Gap => {
                if byte == b'"' {
                    self.small.clear();
                    self.escaped = false;
                    self.state = State::Key;
                } else if byte == b',' {
                    // fall through to the next key
                } else if byte == b'}' {
                    self.state = State::Done;
                } else if !byte.is_ascii_whitespace() {
                    return Err(self.refused(byte, "expected a field name"));
                }
            }
            State::Key => {
                if self.escaped {
                    return Err(self.refused(byte, "field names carry no escapes"));
                }
                match byte {
                    b'\\' => self.escaped = true,
                    b'"' => {
                        let key = String::from_utf8_lossy(&self.small).into_owned();
                        self.key = match key.as_str() {
                            "git" => Key::Git,
                            "tarball_name" => Key::Name,
                            "tarball_base64" => Key::Base64,
                            _ => Key::Other,
                        };
                        self.state = State::Colon;
                    }
                    _ => self.push_small(byte)?,
                }
            }
            State::Colon => {
                if byte == b':' {
                    self.state = State::Quote;
                } else if !byte.is_ascii_whitespace() {
                    return Err(self.refused(byte, "expected a colon after a field name"));
                }
            }
            State::Quote => {
                if byte == b'"' {
                    self.small.clear();
                    self.escaped = false;
                    self.state = if self.key == Key::Base64 {
                        self.open_stage()?;
                        State::Big
                    } else {
                        State::Small
                    };
                } else if !byte.is_ascii_whitespace() {
                    return Err(self.refused(byte, "field values are strings"));
                }
            }
            State::Small => {
                if self.escaped {
                    // The backslash went in with the arm that set
                    // this flag; the escaped byte rides alone, and
                    // the JSON parse at the end decodes the pair.
                    self.escaped = false;
                    self.push_small(byte)?;
                } else {
                    match byte {
                        b'\\' => {
                            self.escaped = true;
                            self.push_small(b'\\')?;
                        }
                        b'"' => {
                            self.end_small()?;
                            self.state = State::Gap;
                        }
                        _ => self.push_small(byte)?,
                    }
                }
            }
            State::Big => {
                if byte == b'"' {
                    self.close_stage()?;
                    self.state = State::Gap;
                } else if byte == b'\\' {
                    return Err(self.refused(byte, "the base64 value carries no escapes"));
                } else {
                    self.carry.push(byte);
                    let aligned = self.carry.len() - self.carry.len() % 4;
                    if aligned == self.carry.len() && aligned < 4096 {
                        return Ok(());
                    }
                    self.decode_into_stage(aligned)?;
                    self.carry.drain(..aligned);
                }
            }
            State::Done => {
                if !byte.is_ascii_whitespace() {
                    return Err(self.refused(byte, "nothing may follow the closing brace"));
                }
                self.tail += 1;
                if self.tail > FIELD_CAP {
                    return Err(SandboxError::Failed(
                        "the seed body carries bytes past its end".to_owned(),
                    ));
                }
            }
        }
        Ok(())
    }

    fn push_small(&mut self, byte: u8) -> Result<(), SandboxError> {
        if self.small.len() >= FIELD_CAP {
            return Err(SandboxError::Failed(format!(
                "the seed body's {} is over the {FIELD_CAP}-byte cap",
                match self.state {
                    State::Key => "field name",
                    _ => "field value",
                }
            )));
        }
        self.small.push(byte);
        Ok(())
    }

    fn end_small(&mut self) -> Result<(), SandboxError> {
        let raw = String::from_utf8_lossy(&std::mem::take(&mut self.small)).into_owned();
        let quoted = format!("\"{raw}\"");
        let value: String = serde_json::from_str(&quoted)
            .map_err(|err| SandboxError::Failed(format!("malformed seed body string: {err}")))?;
        match self.key {
            Key::Git => self.git = Some(value),
            Key::Name => self.name = Some(value),
            _ => {}
        }
        Ok(())
    }

    fn open_stage(&mut self) -> Result<(), SandboxError> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = self.stage_dir.join(format!("rhema-seed-{nanos}.tar.gz"));
        let file = std::fs::File::create(&path)
            .map_err(|err| SandboxError::Failed(format!("cannot stage the seed tarball: {err}")))?;
        self.stage = Some((std::io::BufWriter::with_capacity(256 * 1024, file), path));
        Ok(())
    }

    fn decode_into_stage(&mut self, aligned: usize) -> Result<(), SandboxError> {
        use base64::Engine as _;
        let mut decoded = vec![0u8; aligned / 4 * 3 + 3];
        let written = decode_engine()
            .decode_slice(&self.carry[..aligned], &mut decoded)
            .map_err(|err| {
                SandboxError::Failed(format!("the seed body's base64 is broken: {err}"))
            })?;
        let (writer, _) = self
            .stage
            .as_mut()
            .expect("the stage file opens with the value");
        use std::io::Write as _;
        writer
            .write_all(&decoded[..written])
            .map_err(|err| SandboxError::Failed(format!("cannot stage the seed tarball: {err}")))?;
        Ok(())
    }

    fn close_stage(&mut self) -> Result<(), SandboxError> {
        let final_len = self.carry.len();
        if final_len > 0 {
            self.decode_into_stage(final_len)?;
            self.carry.clear();
        }
        // The stage stays put for finish(): only the writer flushes.
        if let Some((writer, _)) = self.stage.as_mut() {
            use std::io::Write as _;
            writer.flush().map_err(|err| {
                SandboxError::Failed(format!("cannot stage the seed tarball: {err}"))
            })?;
        }
        Ok(())
    }

    fn finish(self) -> Result<SeedIngest, SandboxError> {
        if self.state != State::Done {
            return Err(SandboxError::Failed(format!(
                "the seed body ends mid-{}",
                match self.state {
                    State::Open | State::Gap | State::Done => "envelope",
                    State::Key | State::Colon | State::Quote => "field name",
                    State::Small => "value",
                    State::Big => "tarball",
                }
            )));
        }
        if let Some(url) = self.git {
            return Ok(SeedIngest::Git(url));
        }
        if let Some((_, path)) = self.stage {
            let name = self.name.unwrap_or_else(|| "seed.tar.gz".to_owned());
            return Ok(SeedIngest::Tarball { name, tar_gz: path });
        }
        Err(SandboxError::Failed(
            "the seed body carries neither a git URL nor a tarball".to_owned(),
        ))
    }

    fn refused(&self, byte: u8, why: &str) -> SandboxError {
        SandboxError::Failed(format!(
            "the seed body is malformed at byte {byte:#04x}: {why}"
        ))
    }
}

/// Reads one seed request's body to its staged form. `stage_dir`
/// receives the tarball file when the body carries one; the caller
/// owns the directory's lifetime.
pub async fn ingest_seed<S, E>(
    body: S,
    stage_dir: &std::path::Path,
) -> Result<SeedIngest, SandboxError>
where
    S: Stream<Item = Result<Bytes, E>>,
    E: std::fmt::Display,
{
    let mut stream = std::pin::pin!(body);
    let mut reader = Reader::new(stage_dir);
    loop {
        let chunk = std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await;
        match chunk {
            None => break,
            Some(Ok(bytes)) => reader.feed(&bytes)?,
            Some(Err(err)) => {
                return Err(SandboxError::Failed(format!("the seed body failed: {err}")));
            }
        }
    }
    reader.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ingest over one body, as whole chunks. The stage dir
    /// comes back so the staged file outlives the call.
    async fn staged(body: &[u8]) -> Result<(SeedIngest, tempfile::TempDir), SandboxError> {
        let dir = tempfile::tempdir().expect("the stage dir is made");
        let ingest = ingest_seed(Chunks(vec![Ok(Bytes::copy_from_slice(body))]), dir.path()).await;
        ingest.map(|ingest| (ingest, dir))
    }

    /// A body as fixed chunks: futures-core carries no adaptors, so
    /// the tests roll their own.
    struct Chunks(Vec<Result<Bytes, std::io::Error>>);

    impl Stream for Chunks {
        type Item = Result<Bytes, std::io::Error>;

        fn poll_next(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Self::Item>> {
            if self.0.is_empty() {
                std::task::Poll::Ready(None)
            } else {
                std::task::Poll::Ready(Some(self.0.remove(0)))
            }
        }
    }

    /// A fixture tarball and its base64.
    fn fixture() -> (tempfile::TempDir, Vec<u8>, String) {
        let dir = tempfile::tempdir().expect("the fixture dir is made");
        std::fs::write(dir.path().join("packed.txt"), b"from tar").expect("the file is written");
        let archive = dir.path().join("packed.tar.gz");
        let status = std::process::Command::new("tar")
            .arg("czf")
            .arg(&archive)
            .arg("-C")
            .arg(dir.path())
            .arg("packed.txt")
            .status()
            .expect("tar runs");
        assert!(status.success(), "the fixture tarball is built");
        use base64::Engine as _;
        let base64 = base64::engine::general_purpose::STANDARD
            .encode(std::fs::read(&archive).expect("the tarball is read"));
        (
            dir,
            std::fs::read(&archive).expect("the tarball is read"),
            base64,
        )
    }

    #[tokio::test]
    async fn a_whole_body_ingests_like_a_parsed_one() {
        let (_dir, bytes, base64) = fixture();
        let wire = format!(r#"{{"tarball_base64":"{base64}","tarball_name":"packed.tar.gz"}}"#);
        let (SeedIngest::Tarball { name, tar_gz }, _stage) =
            staged(wire.as_bytes()).await.expect("ingests")
        else {
            panic!("a tarball arrives");
        };
        assert_eq!(name, "packed.tar.gz");
        assert_eq!(std::fs::read(&tar_gz).expect("the stage is read"), bytes);
    }

    #[tokio::test]
    async fn a_chunked_value_ingests_across_the_boundaries() {
        let (_dir, bytes, base64) = fixture();
        // One char at a time through the value: every carry path runs.
        let mut chunks: Vec<Result<Bytes, std::io::Error>> =
            vec![Ok(Bytes::from_static(br#"{"tarball_base64":""#))];
        chunks.extend(
            base64
                .as_bytes()
                .iter()
                .map(|b| Ok::<Bytes, std::io::Error>(Bytes::copy_from_slice(&[*b]))),
        );
        chunks.push(Ok(Bytes::from_static(
            br#"","tarball_name":"chunked.tar.gz"}  "#,
        )));
        let dir = tempfile::tempdir().expect("the stage dir is made");
        let ingest = ingest_seed(Chunks(chunks), dir.path())
            .await
            .expect("ingests");
        let SeedIngest::Tarball { name, tar_gz } = ingest else {
            panic!("a tarball arrives");
        };
        assert_eq!(name, "chunked.tar.gz");
        assert_eq!(std::fs::read(&tar_gz).expect("the stage is read"), bytes);
    }

    #[tokio::test]
    async fn the_name_may_come_before_the_tarball() {
        let (_dir, bytes, base64) = fixture();
        let wire = format!(r#"{{"tarball_name":"first.tar.gz","tarball_base64":"{base64}"}}"#);
        let (SeedIngest::Tarball { name, tar_gz }, _stage) =
            staged(wire.as_bytes()).await.expect("ingests")
        else {
            panic!("a tarball arrives");
        };
        assert_eq!(name, "first.tar.gz");
        assert_eq!(std::fs::read(&tar_gz).expect("the stage is read"), bytes);
    }

    #[tokio::test]
    async fn an_escaped_name_parses() {
        let (_dir, _bytes, base64) = fixture();
        let wire = format!(r#"{{"tarball_base64":"{base64}","tarball_name":"a \"quoted\" name"}}"#);
        let (SeedIngest::Tarball { name, .. }, _stage) =
            staged(wire.as_bytes()).await.expect("ingests")
        else {
            panic!("a tarball arrives");
        };
        assert_eq!(name, r#"a "quoted" name"#);
    }

    #[tokio::test]
    async fn a_git_body_ingests_without_a_stage() {
        let (SeedIngest::Git(url), _stage) = staged(br#"{"git":"https://example.com/repo.git"}"#)
            .await
            .expect("ingests")
        else {
            panic!("a git seed arrives");
        };
        assert_eq!(url, "https://example.com/repo.git");
    }

    #[tokio::test]
    async fn an_unpadded_tail_still_decodes() {
        // base64 without its `=` padding, as some encoders emit.
        let body = br#"{"tarball_base64":"aGVsbG8","tarball_name":"x"}"#;
        let (SeedIngest::Tarball { tar_gz, .. }, _stage) = staged(body).await.expect("ingests")
        else {
            panic!("a tarball arrives");
        };
        assert_eq!(std::fs::read(&tar_gz).expect("the stage is read"), b"hello");
    }

    #[tokio::test]
    async fn a_broken_body_refuses() {
        let cases: [(&[u8], &str); 4] = [
            (b"not json", "no opening brace"),
            (br#"{"tarball_base64":"!!!!"}"#, "bad base64"),
            (br#"{"tarball_base64":"aGk"#, "ends mid-value"),
            (br#"{"git":"x"} trailing"#, "bytes after the brace"),
        ];
        for (body, why) in cases {
            assert!(staged(body).await.is_err(), "{why} must refuse");
        }
    }
}
