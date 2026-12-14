//! The terminal's identity, by its own answer. One XTVERSION round trip
//! (`CSI > 0 q`) names the emulator at the other end of the pipe: the
//! response crosses ssh hops and container boundaries the way the copy
//! itself does, so the answer describes the terminal the user reads,
//! wherever this process runs. VTE answers as `VTE(<firmware>)`, Konsole
//! as `Konsole <version>`, kitty, Ghostty, WezTerm, tmux, and the rest
//! by their own names. One kitty graphics query round trip asks the
//! same pipe whether it draws the protocol's images, the question the
//! environment marks alone cannot answer over ssh.
//!
//! The answer only ever decides whether a copy can say something when
//! it went nowhere. Terminals answer the query or they do not, and the
//! verdict is positive: a name on the drop list says the copy cannot
//! ride the terminal, and every other name, including no name at all,
//! stays silent, because a wrong notice on a terminal that carries the
//! copies is worse than a silent miss on one that does not.
//!
//! The query rides the tty directly, not the crossterm event parser:
//! crossterm has no DCS event, so a `DCS >|` reply would land in its
//! parser's unhandled branch and be eaten. The read holds the tty
//! nonblocking for one bounded window and puts the flags back before
//! returning, whatever the answer.

#[cfg(unix)]
use std::io::Write as _;

/// The XTVERSION query, xterm's `CSI > 0 q`: request the terminal's
/// name and version.
#[cfg_attr(not(unix), allow(dead_code))]
const QUERY: &[u8] = b"\x1b[>0q";

/// How long the answer may take to arrive. Terminals answer in
/// single-digit milliseconds over a live pipe; the budget only bounds
/// the terminals that never answer, and a generous one keeps a slow
/// hop from looking like silence.
#[cfg_attr(not(unix), allow(dead_code))]
const BUDGET_MS: u64 = 200;

/// One poll slice: the loop checks the budget between slices, so the
/// deadline is honored to within one of these.
#[cfg_attr(not(unix), allow(dead_code))]
const SLICE_MS: u16 = 20;

/// A reply's name cannot plausibly grow past this. The buffer cap
/// keeps a terminal that streams garbage through the window from
/// growing the buffer without bound.
#[cfg_attr(not(unix), allow(dead_code))]
const REPLY_CAP: usize = 512;

/// The terminal's XTVERSION name, one bounded round trip, `None` when
/// nothing answered in the budget. The caller caches the answer: the
/// query goes out at most once a session.
#[cfg(unix)]
pub fn version() -> Option<String> {
    round_trip(QUERY, &mut |bytes| parse_version_reply(bytes))
}

/// The non-unix answer: the windows console has no DCS round trip to
/// ride, so no name comes back, and the copy stays silent, the same
/// verdict an unanswered query gets.
#[cfg(not(unix))]
pub fn version() -> Option<String> {
    None
}

/// Whether the named terminal carries OSC 52 copies. Only a positive
/// identification answers no: VTE (gnome-terminal, ptyxis, GNOME
/// Console, whatever embeds the library) parses the sequence and drops
/// it, and Konsole does the same, both without a response, so the
/// copy lands nowhere the user pastes from. Every other terminal,
/// named or unnamed, keeps the silence.
pub fn drops_osc52(name: &str) -> bool {
    name.starts_with("VTE(") || name.starts_with("Konsole")
}

/// The kitty graphics probe, the spec's own detection: a one-pixel
/// *query action* (`a=q`) sent immediately before DA1 (`CSI c`). A
/// terminal that speaks the protocol must answer the query first and
/// the device attributes after; one that does not answers only the
/// attributes. The round trip crosses ssh hops and container
/// boundaries the way the image payload itself does, so the verdict
/// describes the terminal the user reads, wherever this process runs,
/// which is exactly the reach the environment marks lack: they live in
/// the shell the terminal started, and a remote session's environment
/// never sees them.
#[cfg_attr(not(unix), allow(dead_code))]
const GRAPHICS_QUERY: &[u8] = b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c";

/// Whether the terminal at the other end answers the kitty graphics
/// query. Nothing answering within the budget reads as no: an image a
/// terminal never confirmed is an escape it may mislabel as garbage
/// on screen, worse than no image.
#[cfg(unix)]
pub fn answers_kitty_graphics() -> bool {
    round_trip(GRAPHICS_QUERY, &mut parse_graphics_reply).unwrap_or(false)
}

/// The windows console has no kitty protocol to ask, so no image.
#[cfg(not(unix))]
pub fn answers_kitty_graphics() -> bool {
    false
}

/// The verdict inside the bytes so far: `None` keeps the read going,
/// `Some(supports)` ends it. The read ends only when a complete DA1
/// reply is in, so the `c` the device attributes end with never leaks
/// into the app's input as a keystroke, and the query reply's absence
/// at that point is the negative.
#[cfg_attr(not(unix), allow(dead_code))]
fn parse_graphics_reply(bytes: &[u8]) -> Option<bool> {
    const QUERY_REPLY: &[u8] = b"\x1b_Gi=31;";
    const DA1_HEAD: &[u8] = b"\x1b[?";
    let answered = bytes
        .windows(QUERY_REPLY.len())
        .any(|window| window == QUERY_REPLY);
    let head = bytes
        .windows(DA1_HEAD.len())
        .position(|window| window == DA1_HEAD)?;
    let done = bytes[head + DA1_HEAD.len()..].contains(&b'c');
    done.then_some(answered)
}

/// One bounded question-answer round trip on the tty: `query` goes
/// out to the terminal, bytes come back until `parse` says the answer
/// is complete, and the budget ends the read with `None`. The tty is
/// held raw and nonblocking for the window, both states put back on
/// every exit.
#[cfg(unix)]
fn round_trip<T>(query: &[u8], parse: &mut dyn FnMut(&[u8]) -> Option<T>) -> Option<T> {
    let mut out = std::io::stdout();
    let _ = out.write_all(query);
    let _ = out.flush();
    with_tty_raw(|| with_bounded_read(parse))
}

/// The tty's line discipline held off for one call: a reply's bytes
/// arrive with no newline among them, so canonical mode would sit on
/// the whole answer until the budget starved, and a keystroke racing
/// the query would sit with it. The saved flags go back on every exit,
/// so a caller already inside the app's raw mode keeps exactly the
/// mode it had.
#[cfg(unix)]
fn with_tty_raw<T>(f: impl FnOnce() -> Option<T>) -> Option<T> {
    use nix::sys::termios::{SetArg, cfmakeraw, tcgetattr, tcsetattr};
    use std::os::fd::AsFd as _;
    let stdin = std::io::stdin();
    let fd = stdin.as_fd();
    let saved = tcgetattr(fd).ok()?;
    let mut raw = saved.clone();
    cfmakeraw(&mut raw);
    tcsetattr(fd, SetArg::TCSANOW, &raw).ok()?;
    let answer = f();
    let _ = tcsetattr(fd, SetArg::TCSANOW, &saved);
    answer
}

/// The bounded read: poll slices until the deadline, bytes into the
/// buffer, `parse` watching for the reply's completion and ending the
/// read with its answer. Bytes before the answer are skipped, the
/// keystroke that raced the query most likely.
#[cfg(unix)]
fn with_bounded_read<T>(parse: &mut dyn FnMut(&[u8]) -> Option<T>) -> Option<T> {
    use nix::poll::{PollFd, PollFlags, poll};
    use nix::unistd::read;
    use std::os::fd::AsFd as _;
    let stdin = std::io::stdin();
    let borrowed = stdin.as_fd();
    let mut buffer = Vec::new();
    let start = std::time::Instant::now();
    let deadline = std::time::Duration::from_millis(BUDGET_MS);
    while start.elapsed() < deadline {
        let mut fds = [PollFd::new(borrowed, PollFlags::POLLIN)];
        match poll(&mut fds, SLICE_MS) {
            Ok(0) => continue,
            Ok(_) => {}
            Err(_) => return None,
        }
        let mut chunk = [0u8; 256];
        let n = match read(borrowed, &mut chunk) {
            Ok(n) => n,
            Err(_) => return None,
        };
        if n == 0 {
            continue;
        }
        buffer.extend_from_slice(&chunk[..n]);
        if buffer.len() > REPLY_CAP {
            return None;
        }
        if let Some(answer) = parse(&buffer) {
            return Some(answer);
        }
    }
    None
}

/// The name inside the first complete XTVERSION reply in `bytes`, the
/// `DCS >|` head found and the ST tail required, `None` while the
/// reply is absent or still unfinished.
#[cfg_attr(not(unix), allow(dead_code))]
fn parse_version_reply(bytes: &[u8]) -> Option<String> {
    const HEAD: &[u8] = b"\x1bP>|";
    const TAIL: &[u8] = b"\x1b\\";
    let head = bytes
        .windows(HEAD.len())
        .position(|window| window == HEAD)?;
    let rest = &bytes[head + HEAD.len()..];
    let tail = rest.windows(TAIL.len()).position(|window| window == TAIL)?;
    let name = &rest[..tail];
    if name.is_empty() {
        return None;
    }
    String::from_utf8(name.to_vec()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vte_reply_names_the_library() {
        assert_eq!(
            parse_version_reply(b"\x1bP>|VTE(7803)\x1b\\"),
            Some("VTE(7803)".to_owned())
        );
    }

    #[test]
    fn other_terminals_name_themselves() {
        assert_eq!(
            parse_version_reply(b"\x1bP>|kitty(0.42.2)\x1b\\"),
            Some("kitty(0.42.2)".to_owned())
        );
        assert_eq!(
            parse_version_reply(b"\x1bP>|tmux 3.4\x1b\\"),
            Some("tmux 3.4".to_owned())
        );
        assert_eq!(
            parse_version_reply(b"\x1bP>|Konsole 24.12.2\x1b\\"),
            Some("Konsole 24.12.2".to_owned())
        );
    }

    #[test]
    fn a_reply_split_across_reads_parses_once_whole() {
        assert_eq!(
            parse_version_reply(b"\x1bP>|kt"),
            None,
            "an unfinished reply parses as nothing"
        );
        assert_eq!(
            parse_version_reply(b"\x1bP>|VTE(7601)\x1b\\"),
            Some("VTE(7601)".to_owned())
        );
    }

    #[test]
    fn a_keystroke_racing_the_reply_is_skipped() {
        assert_eq!(
            parse_version_reply(b"x\x1bP>|VTE(7803)\x1b\\"),
            Some("VTE(7803)".to_owned())
        );
    }

    #[test]
    fn an_empty_reply_and_no_reply_parse_as_none() {
        assert_eq!(parse_version_reply(b""), None);
        assert_eq!(parse_version_reply(b"\x1bP>|\x1b\\"), None);
        assert_eq!(parse_version_reply(b"hello"), None);
    }

    #[test]
    fn a_non_utf8_name_parses_as_none() {
        assert_eq!(parse_version_reply(b"\x1bP>|\xff\xfe\x1b\\"), None);
    }

    #[test]
    fn a_query_reply_with_da1_names_support() {
        assert_eq!(
            parse_graphics_reply(b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22;28c"),
            Some(true)
        );
    }

    #[test]
    fn an_error_answer_still_names_support() {
        // A terminal that answers the query at all speaks the protocol;
        // the answer's content decides nothing here.
        assert_eq!(
            parse_graphics_reply(b"\x1b_Gi=31;E:22:bad\x1b\\\x1b[?1;2c"),
            Some(true)
        );
    }

    #[test]
    fn da1_alone_names_no_support() {
        assert_eq!(parse_graphics_reply(b"\x1b[?1;2c"), Some(false));
        assert_eq!(parse_graphics_reply(b"\x1b[?62;22c"), Some(false));
    }

    #[test]
    fn a_query_reply_without_da1_keeps_the_read_going() {
        // Ending here would leak the query reply into the caller's
        // input; the DA1 must land first.
        assert_eq!(parse_graphics_reply(b"\x1b_Gi=31;OK\x1b\\"), None);
    }

    #[test]
    fn a_keystroke_racing_the_graphics_reply_is_skipped() {
        assert_eq!(
            parse_graphics_reply(b"j\x1b_Gi=31;OK\x1b\\\x1b[?62;4c"),
            Some(true)
        );
    }

    #[test]
    fn no_reply_and_garbage_keep_the_read_going() {
        assert_eq!(parse_graphics_reply(b""), None);
        assert_eq!(parse_graphics_reply(b"hello"), None);
    }

    #[test]
    fn vte_and_konsole_drop_the_sequence() {
        assert!(
            drops_osc52("VTE(7803)"),
            "gnome-terminal, ptyxis, GNOME Console"
        );
        assert!(drops_osc52("VTE(5212)"));
        assert!(drops_osc52("Konsole 24.12.2"));
    }

    #[test]
    fn every_other_terminal_keeps_the_silence() {
        assert!(!drops_osc52("kitty(0.42.2)"));
        assert!(!drops_osc52("ghostty 1.1.0"));
        assert!(!drops_osc52("WezTerm 20240203-110809-5046fc22"));
        assert!(!drops_osc52("tmux 3.4"));
        assert!(!drops_osc52("XTerm(397)"));
        assert!(!drops_osc52("alacritty 0.15.1"));
        assert!(!drops_osc52("foot(1.20.2)"));
        assert!(!drops_osc52("Microsoft Windows Terminal 1.22"));
        assert!(!drops_osc52("iTerm2 3.5"));
        assert!(!drops_osc52("mintty 3.7.6"));
        assert!(!drops_osc52(""));
    }
}
