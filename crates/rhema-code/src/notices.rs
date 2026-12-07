//! Where the host's warnings go while a frontend runs: the chat's
//! notice line when one listens, the terminal's stderr when none does.
//!
//! Redirecting stderr is not an option. The TUI owns the alternate
//! screen, so a raw write paints over whatever frame is up and the
//! next redraw erases it, which is how a startup warning ends up
//! smeared across the prompt bar. The frontend instead hands the sink
//! its event channel ([`attach`]), and every warning rides the queue
//! the turn tasks already use, landing in the transcript as the app
//! drains it. A process with no frontend (the headless runner, the
//! preview subcommands) never attaches, and the warning keeps its one
//! clean `warning:` line on stderr.
//!
//! The sink is process-global for the reason stderr is: the warnings
//! come from deep inside the assembly, from the picker's task, and
//! from the app's own startup, none of which carry a UI handle.

use std::sync::{Mutex, OnceLock, PoisonError};

use tokio::sync::mpsc::UnboundedSender;

use crate::events::UiEvent;

/// The line's destination.
enum Sink {
    /// No frontend: stderr, the runner's own surface.
    Stderr,
    /// A frontend's event channel.
    Events(UnboundedSender<UiEvent>),
}

/// The process's one sink.
fn sink() -> &'static Mutex<Sink> {
    static SINK: OnceLock<Mutex<Sink>> = OnceLock::new();
    SINK.get_or_init(|| Mutex::new(Sink::Stderr))
}

/// Points [`warn`] at the frontend's event channel. The TUI calls this
/// before its first assembly, the first step that can warn, so nothing
/// prints over a screen it is about to own.
pub(crate) fn attach(events: UnboundedSender<UiEvent>) {
    *sink().lock().unwrap_or_else(PoisonError::into_inner) = Sink::Events(events);
}

/// Reports one host-side warning. The text carries no prefix of its
/// own: the transcript styles notices, and stderr needs the word, so
/// [`route`] adds it where it is spelled.
pub(crate) fn warn(text: impl Into<String>) {
    route(
        &mut sink().lock().unwrap_or_else(PoisonError::into_inner),
        text.into(),
    );
}

/// Delivers one line into `sink`, the seam the tests drive without
/// touching the process's own sink.
fn route(sink: &mut Sink, text: String) {
    match sink {
        Sink::Stderr => eprintln!("warning: {text}"),
        Sink::Events(events) => {
            // A closed channel is a frontend that has left: the line
            // has nowhere left to show, which is not a failure of the
            // step that warned.
            let _ = events.send(UiEvent::Notice { text });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_attached_channel_takes_the_warning_as_a_notice() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut sink = Sink::Events(tx);
        route(&mut sink, "the kits stay off".to_owned());
        match rx.try_recv() {
            Ok(UiEvent::Notice { text }) => assert_eq!(text, "the kits stay off"),
            _ => panic!("the warning did not land as a notice"),
        }
    }

    #[test]
    fn a_left_frontend_swallows_the_line() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        drop(rx);
        let mut sink = Sink::Events(tx);
        // A closed receiver is not a panic: the session goes on.
        route(&mut sink, "nobody is listening".to_owned());
    }
}
