//! The terminal's identity, by its own answer. One XTVERSION round trip
//! (`CSI > 0 q`) names the emulator at the other end of the pipe: the
//! response crosses ssh hops and container boundaries the way the copy
//! itself does, so the answer describes the terminal the user reads,
//! wherever this process runs. VTE answers as `VTE(<firmware>)`, Konsole
//! as `Konsole <version>`, kitty, Ghostty, WezTerm, tmux, and the rest
//! by their own names.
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

use std::io::Write as _;

/// The XTVERSION query, xterm's `CSI > 0 q`: request the terminal's
/// name and version.
const QUERY: &[u8] = b"\x1b[>0q";

/// How long the answer may take to arrive. Terminals answer in
/// single-digit milliseconds over a live pipe; the budget only bounds
/// the terminals that never answer, and a generous one keeps a slow
/// hop from looking like silence.
const BUDGET_MS: u64 = 200;

/// One poll slice: the loop checks the budget between slices, so the
/// deadline is honored to within one of these.
const SLICE_MS: u16 = 20;

/// A reply's name cannot plausibly grow past this. The buffer cap
/// keeps a terminal that streams garbage through the window from
/// growing the buffer without bound.
const REPLY_CAP: usize = 512;

/// The terminal's XTVERSION name, one bounded round trip, `None` when
/// nothing answered in the budget. The caller caches the answer: the
/// query goes out at most once a session.
#[cfg(unix)]
pub fn version() -> Option<String> {
    let mut out = std::io::stdout();
    let _ = out.write_all(QUERY);
    let _ = out.flush();
    reply_within_budget()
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

/// Reads the reply off the tty within the budget, the nonblocking
/// flags restored on every exit.
#[cfg(unix)]
fn reply_within_budget() -> Option<String> {
    use nix::fcntl::{FcntlArg, FcntlArg::F_SETFL, OFlag, fcntl};
    let saved = fcntl(0, FcntlArg::F_GETFL).ok()?;
    let saved = OFlag::from_bits_truncate(saved);
    fcntl(0, F_SETFL(saved | OFlag::O_NONBLOCK)).ok()?;
    let answer = read_until_st(std::time::Instant::now());
    let _ = fcntl(0, F_SETFL(saved));
    answer
}

/// The bounded read: poll slices until the deadline, bytes into the
/// buffer, the parse watching for the reply's tail. The first complete
/// `DCS >| ... ST` in the stream is the answer; bytes before it are
/// skipped, the keystroke that raced the query most likely.
#[cfg(unix)]
fn read_until_st(start: std::time::Instant) -> Option<String> {
    use nix::poll::{PollFd, PollFlags, poll};
    use nix::unistd::read;
    use std::os::fd::AsFd as _;
    let stdin = std::io::stdin();
    let borrowed = stdin.as_fd();
    let mut buffer = Vec::new();
    let deadline = std::time::Duration::from_millis(BUDGET_MS);
    while start.elapsed() < deadline {
        let mut fds = [PollFd::new(borrowed, PollFlags::POLLIN)];
        match poll(&mut fds, SLICE_MS) {
            Ok(0) => continue,
            Ok(_) => {}
            Err(_) => return None,
        }
        let mut chunk = [0u8; 256];
        let n = match read(0, &mut chunk) {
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
        if let Some(name) = parse_version_reply(&buffer) {
            return Some(name);
        }
    }
    None
}

/// The name inside the first complete XTVERSION reply in `bytes`, the
/// `DCS >|` head found and the ST tail required, `None` while the
/// reply is absent or still unfinished.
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
