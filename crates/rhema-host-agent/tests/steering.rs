//! The steered turn loop: notifications appended at the two drain
//! points, deduplicated within a turn, and the no-steering shape
//! untouched.

#![cfg(feature = "mock")]

use std::sync::Arc;
use std::sync::Mutex;

use rhema_core::{
    Content, Event, EventSink, Message, ModelOutput, ModelProvider, ModelRequest, ProviderError,
    Role, StopReason, ToolCall, Usage, async_trait,
};
use rhema_host_agent::{
    AllowAll, HostAgent, HostAgentConfig, Steering, SteeringChain, SteeringKind,
};
use serde::Deserialize;
use serde_json::json;

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum StoredKind {
    Job,
    Subagent,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct StoredNotice {
    kind: StoredKind,
    text: String,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct StoredAutomaticPrompt {
    automatic: bool,
    notices: Vec<StoredNotice>,
}

struct NullSink;

impl EventSink for NullSink {
    fn emit(&mut self, _event: Event<'_>) {}
}

fn tool_call(id: &str, args: serde_json::Value) -> ToolCall {
    ToolCall {
        id: id.into(),
        name: "bash".into(),
        args,
        provider_data: serde_json::Value::Null,
    }
}

fn tool_use_output(call: ToolCall) -> ModelOutput {
    ModelOutput {
        message: Message {
            annotations: Default::default(),
            role: Role::Assistant,
            content: vec![Content::ToolCall(call)],
        },
        stop_reason: StopReason::ToolUse,
        usage: Usage::default(),
    }
}

fn end_turn_output(text: &str) -> ModelOutput {
    ModelOutput {
        message: Message::text(Role::Assistant, text),
        stop_reason: StopReason::EndTurn,
        usage: Usage::default(),
    }
}

/// A steering source serving queued batches in order; an exhausted
/// queue answers empty. Records every drain for the assertions.
struct Scripted(Mutex<Vec<Vec<String>>>);

impl Scripted {
    fn new(batches: Vec<Vec<String>>) -> Arc<Self> {
        Arc::new(Self(Mutex::new(batches)))
    }

    fn drained(&self) -> usize {
        self.0.lock().unwrap().len()
    }
}

impl Steering for Scripted {
    fn drain(&self) -> Vec<String> {
        let mut batches = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if batches.is_empty() {
            Vec::new()
        } else {
            batches.remove(0)
        }
    }
}

/// A steering source whose lines all belong to one automatic feed.
struct Tagged {
    lines: Vec<String>,
    kind: SteeringKind,
}

impl Tagged {
    fn new(lines: &[&str], kind: SteeringKind) -> Arc<Self> {
        Arc::new(Self {
            lines: lines.iter().map(|line| (*line).to_owned()).collect(),
            kind,
        })
    }
}

impl Steering for Tagged {
    fn drain(&self) -> Vec<String> {
        self.lines.clone()
    }

    fn automatic_kind(&self) -> Option<SteeringKind> {
        Some(self.kind)
    }
}

/// A steering source that answers the same line forever, a job the
/// model never fetched, which the driver must still announce only once
/// per turn.
struct Stubborn(String);

impl Steering for Stubborn {
    fn drain(&self) -> Vec<String> {
        vec![self.0.clone()]
    }
}

/// Records every request's message list, then ends the turn (or calls
/// the tool `rounds` times first).
struct Recorder {
    rounds: usize,
    requests: Mutex<Vec<Vec<Message>>>,
}

impl Recorder {
    fn new(rounds: usize) -> Arc<Self> {
        Arc::new(Self {
            rounds,
            requests: Mutex::new(Vec::new()),
        })
    }

    fn requests(&self) -> Vec<Vec<Message>> {
        self.requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

#[async_trait]
impl ModelProvider for Recorder {
    async fn complete(
        &self,
        req: ModelRequest,
        _sink: &mut dyn EventSink,
    ) -> Result<ModelOutput, ProviderError> {
        let mut requests = self
            .requests
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let round = requests.len();
        requests.push(req.messages);
        if round < self.rounds {
            Ok(tool_use_output(tool_call(
                &format!("c{round}"),
                json!({ "command": "true" }),
            )))
        } else {
            Ok(end_turn_output("done"))
        }
    }
}

/// The text of every User-role message in `messages`.
fn user_texts(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter(|m| m.role == Role::User)
        .flat_map(|m| {
            m.content.iter().filter_map(|c| match c {
                Content::Text(text) => Some(text.clone()),
                _ => None,
            })
        })
        .collect()
}

fn message_text(message: &Message) -> &str {
    match message.content.as_slice() {
        [Content::Text(text)] => text,
        content => panic!("expected one text block, got {content:?}"),
    }
}

#[tokio::test]
async fn a_turn_start_announcement_lands_before_the_user_input() {
    let recorder = Recorder::new(0);
    let steering = Scripted::new(vec![vec!["Subagent scout (job-3) has finished.".into()]]);
    let config = HostAgentConfig {
        steering: Some(steering.clone()),
        ..HostAgentConfig::new(recorder.clone(), "m", std::env::temp_dir(), AllowAll)
    };
    let mut agent = HostAgent::new(config).unwrap();
    agent.turn("run it", &mut NullSink).await.unwrap();

    let requests = recorder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        user_texts(&requests[0]),
        vec![
            "Subagent scout (job-3) has finished.".to_owned(),
            "run it".to_owned(),
        ],
        "the notification precedes the user's input; consecutive User messages are valid"
    );
}

#[tokio::test]
async fn a_retry_announces_pending_finishes_before_checking_for_a_final_answer() {
    let recorder = Recorder::new(0);
    let notification = "Subagent scout (job-3) has finished.";
    let steering = Scripted::new(vec![vec![notification.to_owned()]]);
    let config = HostAgentConfig {
        steering: Some(steering),
        ..HostAgentConfig::new(recorder.clone(), "m", std::env::temp_dir(), AllowAll)
    };
    let session = rhema_core::Session {
        history: vec![
            Message::text(Role::User, "first"),
            Message::text(Role::Assistant, "already answered"),
        ],
        ..rhema_core::Session::default()
    };
    let mut agent = HostAgent::from_session(config, session).unwrap();

    let output = agent
        .retry_turn_with_cancel(
            &mut NullSink,
            Arc::new(std::sync::atomic::AtomicBool::new(false)),
        )
        .await
        .unwrap();

    assert_eq!(output.message, Message::text(Role::Assistant, "done"));
    let requests = recorder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        user_texts(&requests[0]).last().map(String::as_str),
        Some(notification)
    );
    let roles: Vec<_> = agent
        .session()
        .history
        .iter()
        .map(|message| message.role)
        .collect();
    assert_eq!(
        roles,
        [Role::User, Role::Assistant, Role::User, Role::Assistant]
    );
}

#[tokio::test]
async fn a_mid_turn_announcement_lands_after_the_tool_round() {
    let recorder = Recorder::new(1);
    let notification = "Subagent scout (job-3) has finished.";
    let steering = Scripted::new(vec![vec![], vec![notification.to_owned()], vec![], vec![]]);
    let config = HostAgentConfig {
        steering: Some(steering.clone()),
        ..HostAgentConfig::new(recorder.clone(), "m", std::env::temp_dir(), AllowAll)
    };
    let mut agent = HostAgent::new(config).unwrap();
    agent.turn("run it", &mut NullSink).await.unwrap();

    let requests = recorder.requests();
    assert_eq!(requests.len(), 2);
    // Turn start: nothing to announce, only the input.
    assert_eq!(user_texts(&requests[0]), vec!["run it".to_owned()]);
    // After the tool round: the notification, then the model decides.
    let second = user_texts(&requests[1]);
    assert_eq!(second.first().map(String::as_str), Some("run it"));
    assert_eq!(second.last().map(String::as_str), Some(notification));
    assert_eq!(second.len(), 2, "one announcement message: {:?}", second);
    // The drain ran at exactly the two points that consumed a batch:
    // turn start and after the tool round, the turn's last step is an
    // end-turn, which drains no further.
    assert_eq!(steering.drained(), 2);
}

#[tokio::test]
async fn an_unfetched_finish_is_announced_once_per_turn() {
    let recorder = Recorder::new(2);
    let steering = Arc::new(Stubborn("Subagent scout (job-3) has finished.".into()));
    let config = HostAgentConfig {
        steering: Some(steering.clone()),
        ..HostAgentConfig::new(recorder.clone(), "m", std::env::temp_dir(), AllowAll)
    };
    let mut agent = HostAgent::new(config).unwrap();
    agent.turn("run it", &mut NullSink).await.unwrap();

    let requests = recorder.requests();
    assert_eq!(requests.len(), 3);
    for (round, messages) in requests.iter().enumerate() {
        assert_eq!(
            user_texts(messages)
                .iter()
                .filter(|t| t.contains("Subagent"))
                .count(),
            1,
            "round {round}: announced exactly once, whatever the drain repeats"
        );
    }
}

#[tokio::test]
async fn several_finishes_coalesce_into_one_message() {
    let recorder = Recorder::new(0);
    let steering = Scripted::new(vec![vec![
        "Subagent scout (job-3) has finished.".into(),
        "Subagent reviewer (job-4) has finished with an error: hit its step budget of 256.".into(),
    ]]);
    let config = HostAgentConfig {
        steering: Some(steering.clone()),
        ..HostAgentConfig::new(recorder.clone(), "m", std::env::temp_dir(), AllowAll)
    };
    let mut agent = HostAgent::new(config).unwrap();
    agent.turn("run it", &mut NullSink).await.unwrap();

    let requests = recorder.requests();
    assert!(
        requests[0][0].annotations.is_empty(),
        "untagged steering keeps the plain message shape"
    );
    let users = user_texts(&requests[0]);
    assert_eq!(users.len(), 2, "the input plus one announcement message");
    assert!(users[0].contains("scout (job-3)") && users[0].contains("reviewer (job-4)"));
    assert_eq!(users[0].lines().count(), 2, "one line per finished job");
}

#[tokio::test]
async fn tagged_finishes_share_one_parseable_automatic_annotation() {
    let recorder = Recorder::new(0);
    let steering = Arc::new(SteeringChain::new(vec![
        Tagged::new(&["Background job abc has finished."], SteeringKind::Job),
        Tagged::new(&["Subagent scout has finished."], SteeringKind::Subagent),
        Tagged::new(&["Background job def has finished."], SteeringKind::Job),
    ]));
    let config = HostAgentConfig {
        steering: Some(steering),
        ..HostAgentConfig::new(recorder.clone(), "m", std::env::temp_dir(), AllowAll)
    };
    let mut agent = HostAgent::new(config).unwrap();
    agent.turn("run it", &mut NullSink).await.unwrap();

    let notification = &agent.session().history[0];
    assert_eq!(notification.role, Role::User);
    assert_eq!(
        message_text(notification),
        "Background job abc has finished.\nSubagent scout has finished.\nBackground job def has finished."
    );
    let expected = json!({
        "automatic": true,
        "notices": [
            { "kind": "job", "text": "Background job abc has finished." },
            { "kind": "subagent", "text": "Subagent scout has finished." },
            { "kind": "job", "text": "Background job def has finished." }
        ]
    });
    assert_eq!(notification.annotation("rhema").cloned(), Some(expected));
    assert_eq!(
        agent
            .session()
            .history
            .iter()
            .filter(|message| message.annotation("rhema").is_some())
            .count(),
        1,
        "one annotated message for the fully tagged drain"
    );

    let parsed: StoredAutomaticPrompt = serde_json::from_value(
        notification
            .annotation("rhema")
            .expect("automatic annotation")
            .clone(),
    )
    .unwrap();
    assert_eq!(
        parsed,
        StoredAutomaticPrompt {
            automatic: true,
            notices: vec![
                StoredNotice {
                    kind: StoredKind::Job,
                    text: "Background job abc has finished.".to_owned(),
                },
                StoredNotice {
                    kind: StoredKind::Subagent,
                    text: "Subagent scout has finished.".to_owned(),
                },
                StoredNotice {
                    kind: StoredKind::Job,
                    text: "Background job def has finished.".to_owned(),
                },
            ],
        }
    );
}

#[tokio::test]
async fn a_mixed_chain_preserves_line_order_and_each_annotation() {
    let recorder = Recorder::new(0);
    let steering = Arc::new(SteeringChain::new(vec![
        Scripted::new(vec![vec!["plain first".to_owned()]]),
        Tagged::new(&["job one", "job two"], SteeringKind::Job),
        Scripted::new(vec![vec!["plain last".to_owned()]]),
        Tagged::new(&["subagent"], SteeringKind::Subagent),
    ]));
    let config = HostAgentConfig {
        steering: Some(steering),
        ..HostAgentConfig::new(recorder.clone(), "m", std::env::temp_dir(), AllowAll)
    };
    let mut agent = HostAgent::new(config).unwrap();
    agent.turn("run it", &mut NullSink).await.unwrap();

    let users = agent
        .session()
        .history
        .iter()
        .filter(|message| message.role == Role::User)
        .collect::<Vec<_>>();
    assert_eq!(
        users
            .iter()
            .map(|message| message_text(message))
            .collect::<Vec<_>>(),
        vec![
            "plain first",
            "job one\njob two",
            "plain last",
            "subagent",
            "run it"
        ]
    );
    let annotations = users[..4]
        .iter()
        .map(|message| message.annotation("rhema").cloned())
        .collect::<Vec<_>>();
    assert_eq!(
        annotations,
        vec![
            None,
            Some(json!({
                "automatic": true,
                "notices": [
                    { "kind": "job", "text": "job one" },
                    { "kind": "job", "text": "job two" }
                ]
            })),
            None,
            Some(json!({
                "automatic": true,
                "notices": [{ "kind": "subagent", "text": "subagent" }]
            })),
        ]
    );
}

#[tokio::test]
async fn a_tagged_finish_is_announced_once_per_turn() {
    let recorder = Recorder::new(1);
    let steering = Tagged::new(&["Background job abc has finished."], SteeringKind::Job);
    let config = HostAgentConfig {
        steering: Some(steering),
        ..HostAgentConfig::new(recorder.clone(), "m", std::env::temp_dir(), AllowAll)
    };
    let mut agent = HostAgent::new(config).unwrap();
    agent.turn("run it", &mut NullSink).await.unwrap();

    let requests = recorder.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[1]
            .iter()
            .filter(|message| message.annotation("rhema").is_some())
            .count(),
        1,
        "the repeated drain does not append a second tagged notice"
    );
}

#[tokio::test]
async fn an_empty_drain_appends_nothing() {
    let recorder = Recorder::new(0);
    let steering = Scripted::new(vec![vec![], vec![]]);
    let config = HostAgentConfig {
        steering: Some(steering.clone()),
        ..HostAgentConfig::new(recorder.clone(), "m", std::env::temp_dir(), AllowAll)
    };
    let mut agent = HostAgent::new(config).unwrap();
    agent.turn("run it", &mut NullSink).await.unwrap();

    let requests = recorder.requests();
    assert_eq!(
        user_texts(&requests[0]),
        vec!["run it".to_owned()],
        "no empty User message for an empty drain"
    );
}

#[tokio::test]
async fn a_separate_turn_reannounces_the_same_unfetched_line() {
    let recorder = Recorder::new(0);
    let steering = Arc::new(Stubborn("Subagent scout (job-3) has finished.".into()));
    let config = HostAgentConfig {
        steering: Some(steering.clone()),
        ..HostAgentConfig::new(recorder.clone(), "m", std::env::temp_dir(), AllowAll)
    };
    let mut agent = HostAgent::new(config).unwrap();
    agent.turn("first", &mut NullSink).await.unwrap();
    agent.turn("second", &mut NullSink).await.unwrap();

    let requests = recorder.requests();
    assert_eq!(requests.len(), 2);
    // The request carries the whole history, so the tail is what the
    // second turn appended: the re-announcement before its input, the
    // dedup does not carry across turns while the report is unfetched.
    let texts = user_texts(&requests[1]);
    let tail: Vec<String> = texts[texts.len() - 2..].to_vec();
    assert_eq!(
        tail,
        vec![
            "Subagent scout (job-3) has finished.".to_owned(),
            "second".to_owned(),
        ]
    );
}

#[tokio::test]
async fn without_steering_the_history_keeps_its_plain_shape() {
    let recorder = Recorder::new(1);
    let mut agent = HostAgent::new(HostAgentConfig::new(
        recorder.clone(),
        "m",
        std::env::temp_dir(),
        AllowAll,
    ))
    .unwrap();
    agent.turn("run it", &mut NullSink).await.unwrap();

    let requests = recorder.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(user_texts(&requests[0]), vec!["run it".to_owned()]);
    let roles: Vec<_> = agent.session().history.iter().map(|m| m.role).collect();
    assert_eq!(
        roles,
        [Role::User, Role::Assistant, Role::Tool, Role::Assistant]
    );
}

/// Two feeds, one slot: the chain drains each source in order and the
/// announcements coalesce into one batch, subagent lines first, job
/// lines second. An empty chain is a legal no-op.
#[test]
fn a_chain_drains_its_sources_in_order() {
    let first = Scripted::new(vec![vec!["first".to_owned()]]);
    let second = Scripted::new(vec![vec!["second".to_owned(), "third".to_owned()]]);
    let chain = Arc::new(rhema_host_agent::SteeringChain::new(vec![
        first.clone() as Arc<dyn Steering>,
        second.clone() as Arc<dyn Steering>,
    ]));
    assert_eq!(
        chain.drain(),
        vec!["first".to_owned(), "second".to_owned(), "third".to_owned(),]
    );
    // One query reached each source: both queues came back empty
    // (`drained` counts the batches left).
    assert_eq!(first.drained(), 0);
    assert_eq!(second.drained(), 0);
    assert!(
        Arc::new(rhema_host_agent::SteeringChain::new(Vec::new()))
            .drain()
            .is_empty(),
        "an empty chain drains empty"
    );
}
