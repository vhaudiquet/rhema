//! Automatic retries for transient model failures.
//!
//! [`Retrying`] wraps any [`ModelProvider`]: a request that failed with a
//! retryable error, a transport timeout, a network failure, or a
//! server-side status (see [`ProviderError::is_retryable`]), is
//! re-issued with backoff from a bounded ladder. Every turn provider the
//! frontends assemble rides one, so a provider hiccup costs a pause
//! instead of the whole turn.
//!
//! The ladder follows the failure. A dead link
//! ([`ProviderError::Network`]) is the local machine's problem, and
//! waiting long can fix it: the ladder runs from a second to five
//! minutes. A struggling server fixes itself in seconds or not at all
//! inside a turn, and every timeout attempt also burns the request's
//! own timeout, so that ladder stays short. Each wait is announced to
//! the sink as an [`Event::RetryWait`] before it runs, so a UI can
//! count it down.
//!
//! A short rate limit ([`ProviderError::RateLimited`] within
//! [`rhema_core::MAX_RATE_LIMIT_WAIT`]) rides no ladder: the provider
//! said how long to wait, so the retry waits that, a bounded number of
//! times.
//!
//! Three rules keep an exchange honest:
//!
//! - A request whose stream already streamed **text** never starts
//!   over, it *continues*. The wire offers no resume: the next
//!   attempt instead carries the streamed text back as a trailing
//!   assistant message, the model writes on from where the link died,
//!   and the answer the caller finally receives stitches the streamed
//!   prefix ahead of the continuation's blocks. Extended thinking is
//!   off for that attempt: the provider wants a thinking block beside
//!   the prefill and the block's signature cannot be rebuilt from
//!   deltas, so keeping it on would fail the turn on a 400. Nothing
//!   durable is ever generated twice, so a flaky link costs a pause,
//!   not the answer.
//!   The continuation rides the same ladder, a link too flaky to
//!   finish still surfaces its error once the ladder runs out, and
//!   the abandoned attempts' token tallies are lost with them (the
//!   final attempt's usage is the turn's).
//! - A stream that died before any durable text, thinking deltas and
//!   half-parsed tool-call arguments only, has nothing to continue
//!   from: no sentence exists for the model to take over, and an
//!   empty assistant message is not an anchor. The retry starts over
//!   instead of failing: the next attempt re-issues the request as it
//!   came, so what the caller watched but that never rides history may
//!   be generated again. The durable answer still never repeats,
//!   streamed text takes the continuation above, never a restart.
//! - A request that "succeeds" without producing anything, a provider
//!   that closed the stream before its first chunk, counts as dead like
//!   any error and retries. If every attempt comes back empty, the
//!   exchange fails naming that fact, rather than completing a turn
//!   nobody saw. An empty answer that carries a stop reason of its own
//!   (a content filter, a refusal, the token ceiling) is the provider's
//!   verdict, not a dead stream: it goes back as it came.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use rhema_core::{
    Content, Event, EventSink, Message, ModelOutput, ModelProvider, ModelRequest, ProviderError,
    Role, StopReason, request::ThinkingEffort,
};

/// The waits before each retry of a dead network link: two quick tries
/// catch an instant recovery nearly free, and the tail, six and a half
/// minutes all told, six attempts, rides out a reassociation or a real
/// outage. The exchange fails when the ladder runs out.
const DEFAULT_NETWORK_LADDER: &[Duration] = &[
    Duration::from_secs(1),
    Duration::from_secs(3),
    Duration::from_secs(30),
    Duration::from_secs(60),
    Duration::from_secs(300),
];

/// The waits before each retry of a struggling server: a transport
/// timeout, a 408 or 5xx status, an exchange that closed before any
/// content. Three attempts, three seconds all told.
const DEFAULT_SERVER_LADDER: &[Duration] = &[Duration::from_secs(1), Duration::from_secs(2)];

/// How many times a short rate limit is waited out before the error
/// surfaces: a request larger than the per-minute window can never
/// fit, and no ladder should spin on it forever.
const RATE_LIMIT_RETRIES: u32 = 4;

/// Added to the provider's own wait: its reset times are rounded and
/// its clock is not ours, so a retry at the exact second can land a
/// hair early and buy another 429.
const RATE_LIMIT_SLACK: Duration = Duration::from_millis(500);

/// Re-issues failed model requests with backoff from a per-failure
/// ladder.
///
/// Every wait is stretched by a random share of itself: subagent jobs
/// fan one conversation out over one provider, so attempts that failed
/// together must not come back together, or the herd walks into the
/// same wall. The share is [`DEFAULT_JITTER`] unless
/// [`with_jitter`](Self::with_jitter) sets another.
pub struct Retrying {
    inner: Arc<dyn ModelProvider>,
    /// Waits before each retry of a dead link; the first entry follows
    /// the second attempt. Its length sets the attempt count.
    network_ladder: Vec<Duration>,
    /// Waits before each retry of a struggling server, and of an
    /// exchange that came back empty. Its length sets the attempt
    /// count.
    server_ladder: Vec<Duration>,
    /// The pause between attempts, injected so runtimes without tokio's
    /// timers (the wasm hosts) supply their own.
    sleeper: Arc<dyn Sleeper>,
    /// The share of each wait added on top at random, see [`jitter`].
    jitter: f64,
}

/// The share of a wait added at random when a wrapper sets none: a
/// quarter, enough to spread a herd of jobs without making a short
/// ladder rung noticeably longer.
pub const DEFAULT_JITTER: f64 = 0.25;

/// Stretches `delay` by a random share of itself, up to `spread` of it.
/// Only upward: a wait the provider named is a floor, never a target to
/// come back under.
pub fn jitter(delay: Duration, spread: f64) -> Duration {
    if spread <= 0.0 || delay.is_zero() {
        return delay;
    }
    // `RandomState` seeds itself per instance, so consecutive calls
    // land on different points of the range without a clock or a
    // dependency, both of which the wasm hosts lack.
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(delay.as_nanos().min(u64::MAX as u128) as u64);
    let unit = (hasher.finish() >> 11) as f64 / (1u64 << 53) as f64;
    delay.mul_f64(1.0 + spread * unit)
}

impl std::fmt::Debug for Retrying {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The inner provider and sleeper are dyn seams: they print as
        // placeholders, the policy prints in full.
        f.debug_struct("Retrying")
            .field("network_ladder", &self.network_ladder)
            .field("server_ladder", &self.server_ladder)
            .finish_non_exhaustive()
    }
}

impl Retrying {
    /// The default policy: the network ladder rides out a real outage,
    /// the server ladder spends three quick tries.
    pub fn new(inner: Arc<dyn ModelProvider>) -> Self {
        Self::with_ladders(
            inner,
            DEFAULT_NETWORK_LADDER.to_vec(),
            DEFAULT_SERVER_LADDER.to_vec(),
        )
    }

    /// An explicit policy: `network_ladder` holds the waits between the
    /// retries of a dead link, `server_ladder` those of a struggling
    /// server and of an exchange that came back empty. Each ladder's
    /// length sets its attempt count, the exchange always runs once,
    /// and an empty ladder means no retries, so the policy can never
    /// silently do nothing.
    pub fn with_ladders(
        inner: Arc<dyn ModelProvider>,
        network_ladder: Vec<Duration>,
        server_ladder: Vec<Duration>,
    ) -> Self {
        Self {
            inner,
            network_ladder,
            server_ladder,
            sleeper: Arc::new(TokioSleeper),
            jitter: DEFAULT_JITTER,
        }
    }

    /// Replaces the pause. The additive knob a wasm frontend turns to
    /// swap tokio's timers for its runtime's sleep.
    pub fn with_sleeper(mut self, sleeper: Arc<dyn Sleeper>) -> Self {
        self.sleeper = sleeper;
        self
    }

    /// Replaces the jitter share: `0.0` makes every wait exact, which a
    /// test asserting the ladder's rungs wants, and a positive share
    /// spreads a herd. See [`jitter`].
    pub fn with_jitter(mut self, spread: f64) -> Self {
        self.jitter = spread.max(0.0);
        self
    }

    /// The wait one rung asks for, jittered.
    fn wait(&self, delay: Duration) -> Duration {
        jitter(delay, self.jitter)
    }
}

/// The pause between retries. A seam because runtimes differ: tokio's
/// timers do not exist in every host (workerd gives wasm no Rust-side
/// timers to fire), so a host injects its own, the same ladder, a
/// different sleep.
#[async_trait]
pub trait Sleeper: Send + Sync {
    /// Waits `duration` out.
    async fn sleep(&self, duration: Duration);
}

/// The tokio pause, today's behavior, the default sleeper.
#[derive(Debug, Clone, Copy, Default)]
pub struct TokioSleeper;

#[async_trait]
impl Sleeper for TokioSleeper {
    async fn sleep(&self, duration: Duration) {
        tokio::time::sleep(duration).await;
    }
}

/// Counts the content events reaching the real sink and keeps the text
/// among them; the retry guards read the count to know whether an
/// attempt was seen, and the continuation builds its anchor from the
/// text. Content is every event but the usage tally, the adapters emit
/// `Usage` ahead of the first delta, and a caller that watched only a
/// tally watched nothing.
struct CountingSink<'a> {
    inner: &'a mut dyn EventSink,
    content: usize,
    /// The text deltas this attempt streamed, in order. Tool-call
    /// argument deltas and thinking do not join: the first is a wire
    /// fragment a model cannot resume, the second never rides history.
    text: String,
}

impl EventSink for CountingSink<'_> {
    fn emit(&mut self, event: Event<'_>) {
        // Usage and the retry announcement are tallies, not generation:
        // neither is content the caller saw, so neither blocks a retry.
        match &event {
            Event::Usage(_) | Event::RetryWait { .. } => {}
            Event::TextDelta(delta) => self.text.push_str(delta),
            _ => {}
        }
        if !matches!(event, Event::Usage(_) | Event::RetryWait { .. }) {
            self.content += 1;
        }
        self.inner.emit(event);
    }
}

#[async_trait]
impl ModelProvider for Retrying {
    async fn complete(
        &self,
        req: ModelRequest,
        sink: &mut dyn EventSink,
    ) -> Result<ModelOutput, ProviderError> {
        // Attempts spent per ladder, the first included. Entry `n` of
        // a ladder is the wait that follows its own `n + 1`th failure,
        // and a miss means the policy is out of tries on that ladder,
        // so the ladder's length, not a separate count, bounds the
        // exchange. The ladders stay independent: one network failure
        // must not eat a server-ladder slot or its waits misread.
        let mut network_spent = 0u32;
        let mut server_spent = 0u32;
        let mut rate_spent = 0u32;
        // The text every attempt of this exchange has streamed: what
        // the caller has already read, and what a continuation anchors
        // on. `carried` is the part streamed before the current
        // attempt, on a success it stitches back ahead of the
        // attempt's own blocks, on a failure it rides the next request
        // as the anchor.
        let mut streamed = String::new();
        let mut carried;
        loop {
            let mut counted = CountingSink {
                inner: &mut *sink,
                content: 0,
                text: String::new(),
            };
            carried = streamed.clone();
            // The continuation's request: the caller's messages with
            // everything streamed so far appended as a trailing
            // assistant message. First attempt, nothing streamed: the
            // request goes out as it came.
            let mut attempt_req = req.clone();
            if !carried.is_empty() {
                // A prefill continuation and extended thinking do not
                // mix: the provider wants the trailing assistant turn to
                // open with the thinking block that preceded it, and
                // that block (signature included) cannot be rebuilt from
                // deltas. The continuation runs without thinking, so the
                // turn finishes instead of dying on a 400.
                attempt_req.params.thinking = ThinkingEffort::Default;
                attempt_req
                    .messages
                    .push(Message::text(Role::Assistant, carried.clone()));
            }
            let attempt = self.inner.complete(attempt_req, &mut counted).await;
            streamed.push_str(&counted.text);
            match attempt {
                // A response with content answers; an empty one the
                // caller never saw content from is a dead exchange,
                // retried below. A success after earlier attempts
                // stitches their text ahead of this attempt's blocks:
                // the caller read those deltas, the committed message
                // must carry them.
                Ok(mut output) if counted.content > 0 || !output.message.content.is_empty() => {
                    if !carried.is_empty() {
                        match output.message.content.first_mut() {
                            Some(Content::Text(first)) => first.insert_str(0, &carried),
                            _ => output
                                .message
                                .content
                                .insert(0, Content::Text(carried.clone())),
                        }
                    }
                    return Ok(output);
                }
                // An empty answer with a stop reason of its own is the
                // provider's verdict, not a dead stream: a content
                // filter, a refusal, or the token ceiling all come back
                // this way. Retrying asks again for the same block and
                // reports a phantom outage; the answer goes back as is.
                Ok(output)
                    if !matches!(
                        output.stop_reason,
                        StopReason::EndTurn | StopReason::ToolUse
                    ) =>
                {
                    return Ok(output);
                }
                // An empty success carries no error to classify, so it
                // rides the server ladder: a provider that closes its
                // own stream early is a server-side oddity, not a dead
                // local link.
                Ok(_) => {
                    if let Some(&delay) = self.server_ladder.get(server_spent as usize) {
                        let delay = self.wait(delay);
                        sink.emit(Event::RetryWait {
                            error: "the provider closed the stream without content",
                            delay,
                            // Attempts count within the ladder that
                            // governs them, so the number never runs
                            // past its total.
                            attempt: server_spent + 1,
                            total: self.server_ladder.len() as u32 + 1,
                        });
                        self.sleeper.sleep(delay).await;
                        server_spent += 1;
                        continue;
                    }
                    return Err(ProviderError::Other(
                        "provider closed the stream without content".to_owned(),
                    ));
                }
                Err(err) => {
                    if !err.is_retryable() {
                        return Err(err);
                    }
                    if let ProviderError::RateLimited { retry_after, .. } = &err {
                        if rate_spent >= RATE_LIMIT_RETRIES {
                            return Err(err);
                        }
                        let delay = self.wait(*retry_after + RATE_LIMIT_SLACK);
                        let message = err.to_string();
                        sink.emit(Event::RetryWait {
                            error: &message,
                            delay,
                            attempt: rate_spent + 1,
                            total: RATE_LIMIT_RETRIES + 1,
                        });
                        self.sleeper.sleep(delay).await;
                        rate_spent += 1;
                        continue;
                    }
                    // A cut the caller watched but that streamed no
                    // durable text, thinking and half-parsed call
                    // fragments only, has no anchor: nothing exists
                    // for the model to take over. It still retries, as
                    // the plain restart below: no text streamed, so
                    // `carried` stays empty and the next attempt
                    // re-issues the request as it came, regenerating
                    // what the caller watched but that never rides
                    // history. A cut that streamed text takes the
                    // anchored continuation instead.
                    let is_network = matches!(err, ProviderError::Network(_));
                    let ladder = if is_network {
                        &self.network_ladder
                    } else {
                        &self.server_ladder
                    };
                    let spent = if is_network {
                        network_spent
                    } else {
                        server_spent
                    };
                    let Some(&delay) = ladder.get(spent as usize) else {
                        return Err(err);
                    };
                    let delay = self.wait(delay);
                    let message = err.to_string();
                    sink.emit(Event::RetryWait {
                        error: &message,
                        delay,
                        // This ladder's own attempts, not both ladders
                        // added up: the count never exceeds its total.
                        attempt: spent + 1,
                        total: ladder.len() as u32 + 1,
                    });
                    self.sleeper.sleep(delay).await;
                    if is_network {
                        network_spent += 1;
                    } else {
                        server_spent += 1;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhema_core::{Content, Message, Role, StopReason, Usage};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// One scripted attempt. The provider plays its steps in order and
    /// counts the calls, so a test can assert how many attempts a
    /// policy spent.
    struct Scripted {
        steps: Mutex<Vec<Attempt>>,
        calls: AtomicUsize,
        /// The requests as each attempt received them, last attempt
        /// last: a continuation is visible in the anchor its request
        /// ends with.
        requests: Mutex<Vec<ModelRequest>>,
    }

    #[derive(Clone, Copy)]
    enum Attempt {
        /// A transport timeout before any byte.
        Timeout,
        /// The link itself died before any byte.
        Network,
        /// A client error: never retryable.
        Auth,
        /// A quota wall: never retryable, whatever the status family.
        RateLimit,
        /// A per-minute window that named its two-second reset.
        ShortRateLimit,
        /// One text delta, then a timeout mid-stream.
        DeltaThenTimeout,
        /// Tool-call deltas, then the link died: the caller watched
        /// content, but nothing durable to anchor on streamed.
        CallThenNetwork,
        /// The prompt's usage tally, then a timeout before any content.
        UsageThenTimeout,
        /// Success; the string is the whole reply ("" = empty).
        Succeed(&'static str),
        /// A success whose message is a tool call alone, no leading
        /// text block for the stitch to merge into.
        SucceedWithCalls,
    }

    impl Scripted {
        fn new(steps: Vec<Attempt>) -> Self {
            Self {
                steps: Mutex::new(steps),
                calls: AtomicUsize::new(0),
                requests: Mutex::new(Vec::new()),
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }

        /// The messages the final attempt received.
        fn last_request_messages(&self) -> Vec<Message> {
            self.requests
                .lock()
                .unwrap()
                .last()
                .expect("at least one attempt ran")
                .messages
                .clone()
        }
    }

    #[async_trait]
    impl ModelProvider for Scripted {
        async fn complete(
            &self,
            req: ModelRequest,
            sink: &mut dyn EventSink,
        ) -> Result<ModelOutput, ProviderError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.requests.lock().unwrap().push(req);
            match self.steps.lock().unwrap().remove(0) {
                Attempt::Timeout => Err(ProviderError::Timeout),
                Attempt::Network => Err(ProviderError::Network("dead link".into())),
                Attempt::Auth => Err(ProviderError::Api {
                    message: "anthropic api error (HTTP 401): bad key".into(),
                    status: Some(401),
                }),
                Attempt::RateLimit => Err(ProviderError::Api {
                    message: "anthropic api error (HTTP 429): rate_limit_error".into(),
                    status: Some(429),
                }),
                Attempt::ShortRateLimit => Err(ProviderError::RateLimited {
                    message: "tokens per min".into(),
                    retry_after: Duration::from_secs(2),
                }),
                Attempt::DeltaThenTimeout => {
                    sink.emit(Event::TextDelta("partial "));
                    Err(ProviderError::Timeout)
                }
                Attempt::CallThenNetwork => {
                    sink.emit(Event::ToolCallStart {
                        id: "t1",
                        name: "bash",
                    });
                    sink.emit(Event::ToolCallArgsDelta {
                        id: "t1",
                        delta: "{\"command\":",
                    });
                    Err(ProviderError::Network("mid-call cut".into()))
                }
                Attempt::UsageThenTimeout => {
                    // The adapters report the prompt this early; a
                    // caller that watched only the tally watched no
                    // content.
                    sink.emit(Event::Usage(Usage {
                        cost_usd: None,
                        input_tokens: 10,
                        output_tokens: 1,
                        cached_input_tokens: 0,
                    }));
                    Err(ProviderError::Timeout)
                }
                Attempt::Succeed(text) => Ok(ModelOutput {
                    message: Message {
                        annotations: Default::default(),
                        role: Role::Assistant,
                        content: if text.is_empty() {
                            Vec::new()
                        } else {
                            vec![Content::Text(text.to_owned())]
                        },
                    },
                    stop_reason: StopReason::EndTurn,
                    usage: Usage::default(),
                }),
                Attempt::SucceedWithCalls => Ok(ModelOutput {
                    message: Message {
                        annotations: Default::default(),
                        role: Role::Assistant,
                        content: vec![Content::ToolCall(rhema_core::ToolCall {
                            id: "t2".into(),
                            name: "bash".into(),
                            args: serde_json::json!({ "command": "make test" }),
                            provider_data: serde_json::Value::Null,
                        })],
                    },
                    stop_reason: StopReason::ToolUse,
                    usage: Usage::default(),
                }),
            }
        }
    }

    /// The text deltas one exchange streamed, in order.
    #[derive(Default)]
    struct Deltas(Vec<String>);

    impl EventSink for Deltas {
        fn emit(&mut self, event: Event<'_>) {
            if let Event::TextDelta(text) = event {
                self.0.push(text.to_owned());
            }
        }
    }

    fn request() -> ModelRequest {
        ModelRequest {
            system: None,
            messages: Vec::new(),
            tools: Vec::new(),
            params: rhema_core::ChatParams::default(),
        }
    }

    fn retried(provider: Arc<Scripted>) -> Retrying {
        // No real waiting: the ladder's shape is a separate test.
        Retrying::with_ladders(
            provider,
            vec![Duration::from_millis(10), Duration::from_millis(20)],
            vec![Duration::from_millis(10), Duration::from_millis(20)],
        )
        .with_jitter(0.0)
    }

    #[test]
    fn a_wait_is_stretched_but_never_shortened() {
        let wait = Duration::from_secs(4);
        // A zero share leaves the rung exactly as the ladder set it.
        assert_eq!(jitter(wait, 0.0), wait);
        assert_eq!(jitter(Duration::ZERO, 0.5), Duration::ZERO);
        // A positive share moves the wait into [d, d * (1 + spread)]
        // and, across calls, off every other call's point: a herd that
        // failed together must not come back together.
        let spread = 0.25;
        let mut seen = std::collections::HashSet::new();
        for _ in 0..32 {
            let jittered = jitter(wait, spread);
            assert!(jittered >= wait, "{jittered:?} shortened the wait");
            assert!(
                jittered <= wait.mul_f64(1.0 + spread),
                "{jittered:?} left the band"
            );
            seen.insert(jittered.as_nanos());
        }
        assert!(seen.len() > 1, "every call landed on the same point");
    }

    #[tokio::test]
    async fn a_failure_before_any_byte_retries_and_answers() {
        let scripted = Arc::new(Scripted::new(vec![
            Attempt::Timeout,
            Attempt::Succeed("recovered"),
        ]));
        let mut sink = Deltas::default();
        let out = retried(scripted.clone())
            .complete(request(), &mut sink)
            .await
            .expect("the second attempt answers");
        assert_eq!(out.message.content, vec![Content::Text("recovered".into())]);
        assert_eq!(scripted.calls(), 2, "one retry spent");
        assert!(sink.0.is_empty(), "a retry re-issues, it never replays");
    }

    #[tokio::test]
    async fn a_midstream_cut_continues_where_it_stopped() {
        let scripted = Arc::new(Scripted::new(vec![
            Attempt::DeltaThenTimeout,
            Attempt::Succeed("rest"),
        ]));
        let mut sink = Deltas::default();
        let out = retried(scripted.clone())
            .complete(request(), &mut sink)
            .await
            .expect("the continuation answers");
        // The committed message carries everything the caller read:
        // the dead attempt's deltas stitched ahead of the rest.
        assert_eq!(
            out.message.content,
            vec![Content::Text("partial rest".into())]
        );
        assert_eq!(out.stop_reason, StopReason::EndTurn);
        assert_eq!(scripted.calls(), 2, "one continuation spent");
        // The continuation's request anchored: the streamed text rides
        // back as a trailing assistant message.
        let messages = scripted.last_request_messages();
        assert_eq!(
            messages.last(),
            Some(&Message::text(Role::Assistant, "partial "))
        );
        // Nothing replays: the dead attempt's only delta reached the
        // sink once. (The scripted success is message-only; a real
        // adapter would stream "rest" as a delta for the live pane,
        // and the committed message above is what the session keeps.)
        assert_eq!(sink.0, vec!["partial "]);
    }

    #[tokio::test]
    async fn a_continuation_survives_repeated_cuts() {
        let scripted = Arc::new(Scripted::new(vec![
            Attempt::DeltaThenTimeout,
            Attempt::DeltaThenTimeout,
            Attempt::Succeed("end"),
        ]));
        let mut sink = Deltas::default();
        let out = retried(scripted.clone())
            .complete(request(), &mut sink)
            .await
            .expect("the second continuation answers");
        assert_eq!(
            out.message.content,
            vec![Content::Text("partial partial end".into())]
        );
        assert_eq!(scripted.calls(), 3);
        // The anchor grows with every cut: the model continues after
        // everything the caller has read, never from scratch.
        let messages = scripted.last_request_messages();
        assert_eq!(
            messages.last(),
            Some(&Message::text(Role::Assistant, "partial partial "))
        );
        assert_eq!(sink.0, vec!["partial ", "partial "], "no attempt replays");
    }

    #[tokio::test]
    async fn a_link_too_flaky_to_finish_surfaces_the_error() {
        let scripted = Arc::new(Scripted::new(vec![
            Attempt::DeltaThenTimeout,
            Attempt::DeltaThenTimeout,
            Attempt::DeltaThenTimeout,
        ]));
        let mut sink = Deltas::default();
        let result = retried(scripted.clone())
            .complete(request(), &mut sink)
            .await;
        assert!(result.is_err(), "the ladder runs out and the truth shows");
        assert_eq!(scripted.calls(), 3, "two continuations, then out of ladder");
    }

    #[tokio::test]
    async fn a_cut_before_any_durable_text_restarts_the_exchange() {
        // Tool-call fragments streamed but no sentence started: there
        // is nothing for the model to take over, so the retry starts
        // over, the next attempt re-issues the request as it came,
        // without an anchor. The fragments never ride history, so
        // regenerating them costs a pause, not a corrupted answer.
        let scripted = Arc::new(Scripted::new(vec![
            Attempt::CallThenNetwork,
            Attempt::SucceedWithCalls,
        ]));
        let mut sink = Deltas::default();
        let out = retried(scripted.clone())
            .complete(request(), &mut sink)
            .await
            .expect("the restart answers");
        assert_eq!(
            out.message.content.len(),
            1,
            "the restarted call, no leftover fragments"
        );
        assert_eq!(scripted.calls(), 2, "the exchange restarted once");
        // The restart's request went out as it came: no trailing
        // assistant message, nothing to anchor on.
        assert!(scripted.last_request_messages().is_empty());
    }

    #[tokio::test]
    async fn a_stitch_lands_beside_calls_not_inside_them() {
        // The continuation opened with a tool call (no leading text):
        // the streamed prefix becomes its own text block ahead of it.
        let scripted = Arc::new(Scripted::new(vec![
            Attempt::DeltaThenTimeout,
            Attempt::SucceedWithCalls,
        ]));
        let mut sink = Deltas::default();
        let out = retried(scripted.clone())
            .complete(request(), &mut sink)
            .await
            .expect("the continuation answers");
        assert_eq!(out.message.content.len(), 2, "text block, then the call");
        assert_eq!(out.message.content[0], Content::Text("partial ".into()));
    }

    #[tokio::test]
    async fn a_usage_tally_alone_does_not_block_the_retry() {
        // The tally the footer gauge reads is not content: a stream
        // that dies right after message_start is redone, because the
        // caller saw no generation from it.
        let scripted = Arc::new(Scripted::new(vec![
            Attempt::UsageThenTimeout,
            Attempt::Succeed("recovered"),
        ]));
        let mut sink = Deltas::default();
        let out = retried(scripted.clone())
            .complete(request(), &mut sink)
            .await
            .expect("the second attempt answers");
        assert_eq!(out.message.content, vec![Content::Text("recovered".into())]);
        assert_eq!(scripted.calls(), 2, "one retry spent");
        assert!(sink.0.is_empty(), "no text was ever streamed");
    }

    #[tokio::test]
    async fn a_client_error_returns_at_once() {
        let scripted = Arc::new(Scripted::new(vec![Attempt::Auth]));
        let mut sink = Deltas::default();
        let result = retried(scripted.clone())
            .complete(request(), &mut sink)
            .await;
        assert!(result.is_err(), "a bad key survives no retry");
        assert_eq!(scripted.calls(), 1, "no attempts wasted");
    }

    #[tokio::test]
    async fn a_rate_limit_returns_at_once() {
        // The ladder waits seconds; a 5-hour usage limit does not clear
        // inside it. Retrying would spend a turn and its tokens for a
        // certain second 429, so the wall surfaces at once.
        let scripted = Arc::new(Scripted::new(vec![Attempt::RateLimit]));
        let mut sink = Deltas::default();
        let result = retried(scripted.clone())
            .complete(request(), &mut sink)
            .await;
        assert!(result.is_err(), "the quota wall surfaces immediately");
        assert_eq!(scripted.calls(), 1, "no attempts wasted on the window");
    }

    /// Records the waits instead of sleeping them.
    #[derive(Default)]
    struct Recorded(Mutex<Vec<Duration>>);

    #[async_trait]
    impl Sleeper for Recorded {
        async fn sleep(&self, duration: Duration) {
            self.0.lock().unwrap().push(duration);
        }
    }

    #[tokio::test]
    async fn a_short_rate_limit_waits_the_named_reset_and_answers() {
        let scripted = Arc::new(Scripted::new(vec![
            Attempt::ShortRateLimit,
            Attempt::Succeed("fits now"),
        ]));
        let sleeper = Arc::new(Recorded::default());
        let mut sink = Deltas::default();
        let out = retried(scripted.clone())
            .with_sleeper(sleeper.clone())
            .with_jitter(0.0)
            .complete(request(), &mut sink)
            .await
            .expect("the window cleared");
        assert_eq!(out.message.content, vec![Content::Text("fits now".into())]);
        assert_eq!(scripted.calls(), 2);
        assert_eq!(
            *sleeper.0.lock().unwrap(),
            vec![Duration::from_secs(2) + RATE_LIMIT_SLACK],
            "the provider's wait, not a ladder rung"
        );
    }

    #[tokio::test]
    async fn a_rate_limit_that_never_clears_surfaces_after_its_retries() {
        let steps = vec![Attempt::ShortRateLimit; RATE_LIMIT_RETRIES as usize + 1];
        let scripted = Arc::new(Scripted::new(steps));
        let sleeper = Arc::new(Recorded::default());
        let mut sink = Deltas::default();
        let result = retried(scripted.clone())
            .with_sleeper(sleeper.clone())
            .with_jitter(0.0)
            .complete(request(), &mut sink)
            .await;
        assert!(matches!(result, Err(ProviderError::RateLimited { .. })));
        assert_eq!(scripted.calls(), RATE_LIMIT_RETRIES as usize + 1);
        assert_eq!(sleeper.0.lock().unwrap().len(), RATE_LIMIT_RETRIES as usize);
    }

    #[tokio::test]
    async fn an_empty_success_is_dead_and_retries() {
        let scripted = Arc::new(Scripted::new(vec![
            Attempt::Succeed(""),
            Attempt::Succeed("real answer"),
        ]));
        let mut sink = Deltas::default();
        let out = retried(scripted.clone())
            .complete(request(), &mut sink)
            .await
            .expect("the retry answers");
        assert_eq!(
            out.message.content,
            vec![Content::Text("real answer".into())]
        );
        assert_eq!(scripted.calls(), 2, "the empty exchange was redone");
    }

    #[tokio::test]
    async fn every_attempt_empty_fails_loudly() {
        let scripted = Arc::new(Scripted::new(vec![Attempt::Succeed(""); 3]));
        let mut sink = Deltas::default();
        let err = retried(scripted.clone())
            .complete(request(), &mut sink)
            .await
            .expect_err("an empty exchange cannot pass silently");
        assert!(
            err.to_string().contains("without content"),
            "names the failure: {err}"
        );
        assert_eq!(scripted.calls(), 3, "the policy ran out");
    }

    /// A sleeper that records the waits it was asked for and answers
    /// immediately: proves the ladder is consulted through the seam.
    struct RecordingShared(Arc<Mutex<Vec<Duration>>>);

    #[async_trait]
    impl Sleeper for RecordingShared {
        async fn sleep(&self, duration: Duration) {
            self.0.lock().unwrap().push(duration);
        }
    }

    #[tokio::test]
    async fn the_pause_rides_the_injected_sleeper() {
        let scripted = Arc::new(Scripted::new(vec![
            Attempt::Timeout,
            Attempt::Succeed("through the seam"),
        ]));
        let waits = Arc::new(Mutex::new(Vec::new()));
        let sleeper = Arc::new(RecordingShared(waits.clone()));
        let retrying = Retrying::with_ladders(
            scripted.clone(),
            vec![Duration::from_millis(40), Duration::from_millis(80)],
            vec![Duration::from_millis(40), Duration::from_millis(80)],
        )
        .with_sleeper(sleeper)
        .with_jitter(0.0);
        let mut sink = Deltas::default();
        retrying
            .complete(request(), &mut sink)
            .await
            .expect("the second attempt answers");
        assert_eq!(*waits.lock().unwrap(), vec![Duration::from_millis(40)]);
    }

    #[tokio::test(start_paused = true)]
    async fn the_ladders_count_their_own_tries() {
        // One network failure and one server failure must each burn
        // their own ladder's FIRST slot: a shared counter would have
        // the server wait read the network failure's slot and emit
        // 60ms instead of 30ms.
        let scripted = Arc::new(Scripted::new(vec![
            Attempt::Network,
            Attempt::Timeout,
            Attempt::Succeed("back"),
        ]));
        let waits = Arc::new(Mutex::new(Vec::new()));
        let sleeper = Arc::new(RecordingShared(waits.clone()));
        let retrying = Retrying::with_ladders(
            scripted.clone(),
            vec![Duration::from_millis(10), Duration::from_millis(20)],
            vec![Duration::from_millis(30), Duration::from_millis(60)],
        )
        .with_sleeper(sleeper)
        .with_jitter(0.0);
        let mut sink = Deltas::default();
        retrying
            .complete(request(), &mut sink)
            .await
            .expect("the third attempt answers");
        assert_eq!(
            *waits.lock().unwrap(),
            vec![Duration::from_millis(10), Duration::from_millis(30)]
        );
        assert_eq!(scripted.calls(), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn an_empty_success_leaves_the_network_ladder_alone() {
        // The empty success rides the server ladder; the following
        // network failure must still read the network ladder from its
        // first slot.
        let scripted = Arc::new(Scripted::new(vec![
            Attempt::Succeed(""),
            Attempt::Network,
            Attempt::Succeed("back"),
        ]));
        let waits = Arc::new(Mutex::new(Vec::new()));
        let sleeper = Arc::new(RecordingShared(waits.clone()));
        let retrying = Retrying::with_ladders(
            scripted.clone(),
            vec![Duration::from_millis(10), Duration::from_millis(20)],
            vec![Duration::from_millis(30)],
        )
        .with_sleeper(sleeper)
        .with_jitter(0.0);
        let mut sink = Deltas::default();
        retrying
            .complete(request(), &mut sink)
            .await
            .expect("the third attempt answers");
        assert_eq!(
            *waits.lock().unwrap(),
            vec![Duration::from_millis(30), Duration::from_millis(10)]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_dead_link_walks_the_whole_network_ladder() {
        let scripted = Arc::new(Scripted::new(vec![
            Attempt::Network,
            Attempt::Network,
            Attempt::Network,
            Attempt::Succeed("back"),
        ]));
        // The waits sum to 70ms, the network ladder ran to its end and
        // the fourth attempt answered. The server ladder here would
        // have given up one attempt earlier.
        let retrying = Retrying::with_ladders(
            scripted.clone(),
            vec![
                Duration::from_millis(10),
                Duration::from_millis(20),
                Duration::from_millis(40),
            ],
            vec![Duration::from_millis(10), Duration::from_millis(20)],
        )
        .with_jitter(0.0);
        let mut sink = Deltas::default();
        let started = tokio::time::Instant::now();
        let out = retrying
            .complete(request(), &mut sink)
            .await
            .expect("the last attempt answers");
        assert_eq!(started.elapsed(), Duration::from_millis(70));
        assert_eq!(scripted.calls(), 4);
        assert_eq!(out.message.content, vec![Content::Text("back".into())]);
    }

    #[tokio::test]
    async fn a_struggling_server_gets_the_short_ladder() {
        // Three timeouts burn the server ladder out, two waits, three
        // attempts, where the same failures on a dead link would have
        // had one more try coming.
        let scripted = Arc::new(Scripted::new(vec![Attempt::Timeout; 3]));
        let retrying = Retrying::with_ladders(
            scripted.clone(),
            vec![
                Duration::from_millis(10),
                Duration::from_millis(20),
                Duration::from_millis(40),
            ],
            vec![Duration::from_millis(10), Duration::from_millis(20)],
        );
        let mut sink = Deltas::default();
        let err = retrying
            .complete(request(), &mut sink)
            .await
            .expect_err("the short ladder runs out");
        assert_eq!(err, ProviderError::Timeout);
        assert_eq!(scripted.calls(), 3);
    }

    /// Records the retry announcements as they cross to the caller.
    #[derive(Default)]
    struct Announcements(Vec<(String, Duration, u32, u32)>);

    impl EventSink for Announcements {
        fn emit(&mut self, event: Event<'_>) {
            if let Event::RetryWait {
                error,
                delay,
                attempt,
                total,
            } = event
            {
                self.0.push((error.to_owned(), delay, attempt, total));
            }
        }
    }

    #[tokio::test]
    async fn the_wait_is_announced_before_it_runs() {
        let scripted = Arc::new(Scripted::new(vec![
            Attempt::Network,
            Attempt::Succeed("recovered"),
        ]));
        let sink = Announcements::default();
        let retrying = Retrying::with_ladders(
            scripted.clone(),
            vec![Duration::from_secs(3), Duration::from_secs(30)],
            vec![Duration::from_secs(1)],
        )
        .with_jitter(0.0);
        let mut sink = sink;
        retrying
            .complete(request(), &mut sink)
            .await
            .expect("the second attempt answers");
        assert_eq!(
            sink.0,
            vec![(
                "network error: dead link".to_owned(),
                Duration::from_secs(3),
                1,
                3,
            )]
        );
        // Two calls: the announcement passed through the counting sink
        // without counting as content, or the retry never would have
        // run.
        assert_eq!(scripted.calls(), 2);
    }
}

#[cfg(test)]
mod verdict_and_continuation_tests {
    use super::*;
    use rhema_core::Usage;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// One scripted attempt per call, in order.
    enum Attempt {
        /// A timeout before any byte.
        Timeout,
        /// A dead link before any byte.
        Network,
        /// One text delta, then a timeout mid-stream.
        DeltaThenTimeout,
        /// A provider verdict with no content: a content filter.
        Blocked,
        /// A complete answer.
        Answer(&'static str),
    }

    struct Scripted {
        steps: Mutex<Vec<Attempt>>,
        calls: AtomicUsize,
        requests: Mutex<Vec<ModelRequest>>,
    }

    impl Scripted {
        fn new(steps: Vec<Attempt>) -> Self {
            Self {
                steps: Mutex::new(steps),
                calls: AtomicUsize::new(0),
                requests: Mutex::new(Vec::new()),
            }
        }
    }

    #[async_trait]
    impl ModelProvider for Scripted {
        async fn complete(
            &self,
            req: ModelRequest,
            sink: &mut dyn EventSink,
        ) -> Result<ModelOutput, ProviderError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.requests.lock().unwrap().push(req);
            match self.steps.lock().unwrap().remove(0) {
                Attempt::Timeout => Err(ProviderError::Timeout),
                Attempt::Network => Err(ProviderError::Network("dead link".into())),
                Attempt::DeltaThenTimeout => {
                    sink.emit(Event::TextDelta("partial "));
                    Err(ProviderError::Timeout)
                }
                Attempt::Blocked => Ok(ModelOutput {
                    message: Message {
                        annotations: Default::default(),
                        role: Role::Assistant,
                        content: Vec::new(),
                    },
                    stop_reason: StopReason::Other("SAFETY".into()),
                    usage: Usage::default(),
                }),
                Attempt::Answer(text) => Ok(ModelOutput {
                    message: Message::text(Role::Assistant, text),
                    stop_reason: StopReason::EndTurn,
                    usage: Usage::default(),
                }),
            }
        }
    }

    #[derive(Default)]
    struct Watched {
        waits: Vec<(u32, u32)>,
    }

    impl EventSink for Watched {
        fn emit(&mut self, event: Event<'_>) {
            if let Event::RetryWait { attempt, total, .. } = event {
                self.waits.push((attempt, total));
            }
        }
    }

    fn retried(scripted: Arc<Scripted>) -> Retrying {
        Retrying::with_ladders(
            scripted,
            vec![Duration::from_millis(1), Duration::from_millis(1)],
            vec![Duration::from_millis(1), Duration::from_millis(1)],
        )
    }

    fn request() -> ModelRequest {
        ModelRequest {
            system: None,
            messages: Vec::new(),
            tools: Vec::new(),
            params: rhema_core::ChatParams::default(),
        }
    }

    /// A content filter comes back as an empty message with a stop
    /// reason of its own. Retrying it spends the whole ladder to get
    /// the same block and then reports a phantom outage.
    #[tokio::test]
    async fn an_empty_verdict_is_not_retried() {
        let scripted = Arc::new(Scripted::new(vec![Attempt::Blocked]));
        let mut sink = Watched::default();

        let out = retried(scripted.clone())
            .complete(request(), &mut sink)
            .await
            .expect("the verdict is an answer");

        assert_eq!(scripted.calls.load(Ordering::SeqCst), 1, "no retry spent");
        assert_eq!(out.stop_reason, StopReason::Other("SAFETY".into()));
        assert!(out.message.content.is_empty());
        assert!(sink.waits.is_empty());
    }

    /// A mid-stream cut after visible text continues from the anchor,
    /// and the continuation drops thinking: the prefill cannot carry
    /// the thinking block the provider requires beside it.
    #[tokio::test]
    async fn a_continuation_turns_thinking_off() {
        let scripted = Arc::new(Scripted::new(vec![
            Attempt::DeltaThenTimeout,
            Attempt::Answer("on"),
        ]));
        let mut req = request();
        req.params.thinking = ThinkingEffort::High;
        let mut sink = Watched::default();

        retried(scripted.clone())
            .complete(req, &mut sink)
            .await
            .expect("the continuation answers");

        let requests = scripted.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].params.thinking, ThinkingEffort::High);
        assert_eq!(
            requests[1].params.thinking,
            ThinkingEffort::Default,
            "the prefill continuation runs without thinking"
        );
        assert_eq!(
            requests[1].messages.last().map(|message| message.role),
            Some(Role::Assistant),
            "the anchor rides the request"
        );
    }

    /// Each retry announcement counts its own ladder's attempts, so the
    /// number never runs past its total when both ladders are in play.
    #[tokio::test]
    async fn a_retry_announcement_never_exceeds_its_total() {
        let scripted = Arc::new(Scripted::new(vec![
            Attempt::Timeout,
            Attempt::Network,
            Attempt::Timeout,
            Attempt::Network,
            Attempt::Answer("done"),
        ]));
        let mut sink = Watched::default();

        retried(scripted)
            .complete(request(), &mut sink)
            .await
            .expect("the last attempt answers");

        assert_eq!(sink.waits.len(), 4, "{:?}", sink.waits);
        for (attempt, total) in &sink.waits {
            assert!(attempt <= total, "{attempt} of {total}");
        }
        assert_eq!(
            sink.waits
                .iter()
                .map(|(attempt, _)| *attempt)
                .collect::<Vec<_>>(),
            [1, 1, 2, 2],
            "each ladder counts its own attempts"
        );
    }
}
