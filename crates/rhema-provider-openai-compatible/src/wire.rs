//! OpenAI-compatible wire types and the pure mapping between them and
//! rhema-core's model. No I/O here, [`crate::provider`] drives these
//! functions.
//!
//! This is the generic dialect: the same shape OpenAI's API speaks and the
//! compatible servers imitate (vLLM, LM Studio, llama.cpp's OpenAI mode,
//! proxies). Where a server's behavior is unknown, the mapping tolerates
//! the widest set of dialects rather than specializing on one. Mapping
//! constraints (the wire has a role for everything rhema-core has):
//! - `model` is passed through verbatim and never validated here: the
//!   server owns rejection, so a malformed request surfaces as a 400 mapped
//!   to [`ProviderError::Api`].
//! - Roles map one-to-one after [`ModelRequest::normalized`] has folded
//!   every `Role::System` message into `ModelRequest.system`, which becomes
//!   the single leading `system` message (text blocks joined by a blank
//!   line). `Role::User` and `Role::Assistant` map to their like-named
//!   roles; text blocks of one message are joined by a blank line into the
//!   single `content` string.
//! - A user turn carrying [`Content::Image`] blocks maps to a content parts
//!   array, one part per content block in order, each text block a `text`
//!   part and each image an `image_url` part whose url is a
//!   `data:{media type};base64,…` URI. A turn with no images keeps the bare
//!   joined string: text-only traffic stays byte-identical on the wire, and
//!   strict servers predate the parts shape. Assistant and tool messages
//!   never carry parts.
//! - An assistant turn with text and/or tool calls becomes ONE wire message:
//!   `content` is omitted when there is no text, `tool_calls` when there are
//!   no calls. Servers reject assistant messages with neither, so an empty
//!   assistant turn is dropped from history.
//! - Tool results become `{role: "tool", tool_call_id, content}` messages,
//!   one per result block, matched by id, whichever rhema message carries
//!   them. A result's images (`ToolResult::images`) have no wire home
//!   because tool messages accept text parts only, so each is named in a
//!   trailing note. `ToolResult::is_error` has no wire representation;
//!   the content text alone must tell the model the call failed.
//! - `ToolCall::provider_data` carries only the reasoning the call claims
//!   from the stream; OpenAI-style call ids are plain strings that
//!   round-trip on the wire, so there is nothing else opaque to carry.
//! - Tool specs map to `[{type: "function", function: {name, description,
//!   parameters}}]`, with `parameters` passed through verbatim.
//! - Every call streams (`stream: true`) with
//!   `stream_options: {include_usage: true}`, without the flag OpenAI and
//!   most compatible servers send no usage at all in a streamed response.
//!   Servers that ignore `stream_options` simply omit the usage chunk; the
//!   mapping then degrades to zero usage, never an error.
//! - The output token ceiling rides in `max_tokens`, the field the sibling
//!   adapters send and the one every compatible server accepts. OpenAI's
//!   newer `max_completion_tokens` is deliberately not used: generic
//!   servers predate it.
//! - A named thinking effort rides in `reasoning_effort`; absent, the
//!   server's default stands.
//! - A request-root `cache_control: {"type": "ephemeral"}` rides only
//!   where [`Dialect::automatic_cache_control`] names one for the model
//!   id: the vendors that cache solely on explicit request (behind
//!   OpenRouter, Anthropic and Alibaba's Qwen). The generic dialects
//!   send none, their servers cache implicitly, and the field would be
//!   dead weight at best.
//! - The conversation id ([`ChatParams::session_id`]) rides as
//!   `session_id` only where [`Dialect::sends_session_id`] says so,
//!   OpenRouter's sticky-routing key. The other servers reject unknown
//!   top-level fields, and none of their routing reads one.
//! - The same id rides as `prompt_cache_key`, the cache-routing key,
//!   where [`Dialect::sends_prompt_cache_key`] takes it: OpenAI's home
//!   dialect on both request shapes, Mistral's chat body only, the
//!   loosest dialect nowhere.
//! - Streaming chunks: `delta.content` becomes one `TextDelta` per
//!   non-empty piece. It is usually a bare string; Mistral's list arm
//!   (typed `text` and `thinking` chunks) is read too, with thinking
//!   emitted as `ThinkingDelta`. A `{"data": {...}}` event wrapper is
//!   accepted by the transport. `delta.tool_calls[]` fragments are keyed
//!   by `index`; the FIRST fragment of an index emits `ToolCallStart`
//!   (the wire id, or a synthesized `call_{index}` when absent) and every
//!   non-empty
//!   `function.arguments` fragment emits `ToolCallArgsDelta`. Id and name
//!   arrive on the first fragment of an index and argument text in pieces;
//!   the assembler never assumes both arrived together.
//! - The assembled message carries the streamed text as one part, chunk
//!   boundaries are transport artifacts, and per-chunk parts would be
//!   replayed next request joined by blank lines, teaching the model to
//!   emit `token\n\ntoken` prose, then tool calls
//!   in ascending index order. A call's arguments are the concatenated
//!   fragments parsed as JSON; an unparseable payload wraps as
//!   `{"_openai_args_text": <raw>}`, a malformed call must not fail the
//!   turn. Empty arguments become `{}`.
//! - `finish_reason` maps onto rhema-core's stop reason, with any tool call
//!   in the assembled message winning as
//!   [`StopReason::ToolUse`], the same
//!   rule as the sibling adapters. The legacy `"function"` reason maps to
//!   `ToolUse` beside `"tool_calls"`.
//! - `delta.reasoning_content` and Mistral's `thinking` content chunks
//!   become `ThinkingDelta` pieces; reasoning streamed before a tool call
//!   is claimed by that call and replayed on assistant messages as
//!   `reasoning_content` for OpenAI-shaped dialects, or as a structured
//!   `thinking` content chunk for Mistral. Other provider-specific delta
//!   fields have no rhema-core counterpart and are ignored.
//! - Errors: a non-2xx body is `{"error": {code, message, type}}`; the
//!   mapper keeps `error.message` and falls back to the raw body. A server
//!   can also fail mid-stream with a `data: {"error": ...}` chunk (then
//!   closing the stream), which surfaces as the same
//!   [`ProviderError::Api`].
//! - Models: `GET {base}/models` returns `{"data": [{...}]}`. The generic
//!   listing guarantees only `data[].id`; `name`, `description`, and
//!   `context_length` are read when present and everything else is
//!   defaulted, no field is invented.
//!
//! [`ChatParams::session_id`]: rhema_core::request::ChatParams::session_id

use std::collections::BTreeMap;

use rhema_core::event::{Event, EventSink};
use rhema_core::message::{Content, Message, Role};
use rhema_core::output::{ModelOutput, StopReason, Usage};
use rhema_core::provider::ProviderError;
use rhema_core::request::{ModelRequest, ThinkingEffort};
use rhema_core::tool::{ToolCall, ToolResult};
use rhema_provider::{Allowance, ModelCard};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

/// Marker key wrapping an unparseable streamed arguments payload so the
/// call still round-trips through history.
/// The wire's per-dialect knobs: the name each server family spells its
/// deviations under. The chat-completions vocabulary is shared; these
/// keys, and only these keys, differ between the crates that speak it.
/// `rhema-provider-openrouter`, `…-copilot`, and `…-llama-cpp` build
/// their own [`Dialect`] from these fields and reuse everything else in
/// this module.
#[derive(Debug, Clone, Copy)]
pub struct Dialect {
    /// The key an unparseable tool-call argument string wraps under, so
    /// a malformed call survives into the transcript instead of ending
    /// the turn.
    pub args_key: &'static str,
    /// The key an assistant message replays its chain of thought under,
    /// when the server wants it back to continue across tool calls;
    /// `None` for servers that reject the field.
    pub assistant_reasoning_key: Option<&'static str>,
    /// Whether the reasoning the server streams is opaque and meant only
    /// for replay, never for display. Such a server sends encrypted
    /// reasoning blobs (SubQ); the assembler keeps them for the next
    /// request but emits no [`Event::ThinkingDelta`].
    pub reasoning_is_opaque: bool,
    /// Whether assistant reasoning rides in `content` as Mistral's
    /// structured `thinking` chunks instead of a top-level message field.
    /// Such dialects keep `assistant_reasoning_key` at `None`: their
    /// assistant schema forbids the extra key.
    pub replays_reasoning_as_thinking: bool,
    /// The key a thinking level is sent under.
    pub effort_key: &'static str,
    /// Whether the dialect sends `stream_options: {include_usage: true}`.
    /// OpenAI shapes do; OpenRouter's usage is unconditional and the
    /// opt-in there is deprecated.
    pub sends_stream_options: bool,
    /// Whether the dialect forwards the request's conversation id
    /// ([`ChatParams::session_id`]) as the wire's `session_id`. Only
    ///
    /// [`ChatParams::session_id`]: rhema_core::request::ChatParams::session_id
    /// OpenRouter does: the key drives its sticky routing, and its
    /// schema names the field. The other servers behind this dialect
    /// reject unknown top-level fields (Mistral's `extra_forbidden`,
    /// llama.cpp's strict schema), and their routing has nothing to
    /// key on.
    pub sends_session_id: bool,
    /// Where the dialect takes `prompt_cache_key`, the cache-routing
    /// key: the conversation id rides as the value, so a
    /// conversation's requests share one routing hint and the server
    /// keeps their prefix warm. `None` sends nothing, the honest
    /// default; `Chat` names the chat-completions body only, Mistral's
    /// documented surface; `Both` adds the Responses body, OpenAI's
    /// documented surface for either API.
    pub sends_prompt_cache_key: PromptCacheKeyRoute,
    /// The wire spelling of a thinking level; `None` sends nothing and
    /// the server's default stands.
    pub reasoning_effort: fn(ThinkingEffort) -> Option<Value>,
    /// The request-root prompt-cache directive a model id needs, when
    /// its vendor caches only on explicit request (OpenRouter's
    /// `cache_control`, [`{"type": "ephemeral"}`]). A fn of the verbatim
    /// model id, so one dialect can opt in per vendor: `None` sends
    /// nothing and the vendor's automatic caching stands, the honest
    /// default, explicit opt-ins would be dead weight on servers that
    /// cache by themselves.
    pub automatic_cache_control: fn(&str) -> Option<Value>,
    /// Where the driver's routing object serializes
    /// ([`UpstreamField`]). `Provider` everywhere but the gateway
    /// family: a field only one server documents stays off every other
    /// body.
    pub upstream_field: UpstreamField,
}

/// The effort spelling for dialects that never send one: the thinking
/// level is a server-side knob there (a llama.cpp launch flag, say),
/// not a request field.
pub fn no_effort(_thinking: ThinkingEffort) -> Option<Value> {
    None
}

/// The cache directive for dialects whose servers cache implicitly: no
/// vendor behind them needs the request-root opt-in, so no id maps to
/// one and `cache_control` never rides the request.
pub fn no_cache_control(_model: &str) -> Option<Value> {
    None
}

/// The dialect this crate implements: the OpenAI-shaped chat
/// completions API, OpenAI itself, DeepSeek-style servers, and the
/// generic proxies that copy them.
/// How far `prompt_cache_key` travels on one dialect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptCacheKeyRoute {
    /// Nowhere: the field stays off the body.
    None,
    /// The chat-completions body only.
    Chat,
    /// The chat-completions and the Responses bodies.
    Both,
}

impl PromptCacheKeyRoute {
    /// Whether the chat-completions body takes the key.
    pub fn chat(self) -> bool {
        !matches!(self, Self::None)
    }

    /// Whether the Responses body takes the key.
    pub fn responses(self) -> bool {
        matches!(self, Self::Both)
    }
}

/// Where a dialect's request-root routing object rides: the one body
/// field the aggregators spell differently. The driver-facing value is
/// the same either way, the routing preference the transport carries
/// (`OpenAiCompatibleProvider::with_upstream`); only its wire spelling
/// follows the addressed family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpstreamField {
    /// The request-root `provider` object, OpenRouter's spelling.
    Provider,
    /// The request-root `providerOptions` object with the routing
    /// under its `gateway` key, Vercel AI Gateway's spelling.
    GatewayOptions,
}

/// The annotation an opaque-reasoning dialect stores a text-only
/// assistant turn's encrypted reasoning under: the core [`Message`] has
/// no wire field for it, and SubQ requires the string replayed
/// unchanged on the next turn. Only dialects with
/// [`Dialect::reasoning_is_opaque`] write or read it.
pub const OPAQUE_REASONING_ANNOTATION: &str = "rhema.opaque_reasoning";

/// Any server speaking the OpenAI chat-completions dialect, addressed by
/// its own defaults: the shape an unknown OpenAI-compatible server
/// speaks, nothing on it that the loosest server in the family would
/// reject.
pub const OPENAI_COMPATIBLE: Dialect = Dialect {
    args_key: "_openai_args_text",
    assistant_reasoning_key: Some("reasoning_content"),
    reasoning_is_opaque: false,
    replays_reasoning_as_thinking: false,
    effort_key: "reasoning_effort",
    sends_stream_options: true,
    sends_session_id: false,
    sends_prompt_cache_key: PromptCacheKeyRoute::None,
    reasoning_effort: reasoning_effort_value,
    automatic_cache_control: no_cache_control,
    upstream_field: UpstreamField::Provider,
};

/// OpenAI itself, home route: its own API, its own schema, so it takes
/// every field its docs name. The cache-routing key rides both
/// request shapes, routing one conversation's requests to the same
/// cache server.
pub const OPENAI: Dialect = Dialect {
    sends_prompt_cache_key: PromptCacheKeyRoute::Both,
    ..OPENAI_COMPATIBLE
};

// --- Request wire types (serialize) ---

/// The `POST {base}/chat/completions` request body. Always streaming, with
/// the usage-only final chunk requested.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ChatCompletionRequest {
    /// Model identifier, passed through verbatim.
    pub model: String,
    /// Conversation turns.
    pub messages: Vec<WireMessage>,
    /// Tools offered this step, when any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<WireTool>>,
    /// Always `true`: the provider only speaks the streaming dialect.
    pub stream: bool,
    /// Requests the usage-only final chunk where the dialect sends it;
    /// without the flag those servers send no token accounting on a
    /// streamed call.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_options: Option<WireStreamOptions>,
    /// Sampling temperature, when set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// Nucleus-sampling threshold, when set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f32>,
    /// Output token ceiling, when set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// Stop sequences, when any.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stop: Vec<String>,
    /// The request-root prompt-cache opt-in the dialect's fn named for
    /// this model, when one exists ([`Dialect::automatic_cache_control`]).
    /// OpenRouter's spelling of the directive every explicit-opt-in
    /// vendor translates; absent, the vendor caches, or not, by its own
    /// default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<Value>,
    /// The request's conversation id, when the dialect forwards it and
    /// the driver named one ([`Dialect::sends_session_id`]). Absent,
    /// the server derives whatever it needs from the messages alone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The cache-routing key, when the dialect takes it
    /// ([`Dialect::sends_prompt_cache_key`]): the conversation id
    /// again, under the OpenAI spelling Mistral adopted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_cache_key: Option<String>,
    /// The request-root `provider` object an aggregator reads as its
    /// upstream routing, when the driver narrowed the set. OpenRouter's
    /// spelling of the preference; no other server family documents it,
    /// and their drivers leave it unset.
    #[serde(rename = "provider", skip_serializing_if = "Option::is_none")]
    pub upstream: Option<Value>,
    /// The request-root `providerOptions` object when the dialect
    /// routes there ([`Dialect::upstream_field`] at `GatewayOptions`),
    /// Vercel AI Gateway's spelling, the routing under its `gateway`
    /// key. Exactly one of this and [`Self::upstream`] carries the
    /// driver's routing object.
    #[serde(rename = "providerOptions", skip_serializing_if = "Option::is_none")]
    pub provider_options: Option<Value>,
    /// The dialect's effort field, one entry under the server family's
    /// own key. Flattened so the wire sees `{"…effort_key": …}` at the
    /// top level, exactly where each family looks for it.
    #[serde(flatten)]
    pub effort: std::collections::BTreeMap<String, Value>,
}

/// The `stream_options` request field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct WireStreamOptions {
    /// Ask for the usage-only final chunk.
    pub include_usage: bool,
}

/// A message's `content`: the text-only dialect's bare string, or the
/// multimodal parts array a user turn carries when it has images.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum WireContent {
    /// The bare joined text, the shape every compatible server accepts,
    /// including ones predating content parts.
    Text(String),
    /// One part per content block, in order.
    Parts(Vec<WirePart>),
}

/// One entry of a content parts array, keyed by its `type`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WirePart {
    /// A piece of the turn's text.
    Text {
        /// The text itself.
        text: String,
    },
    /// A reasoning block, replayed as Mistral's structured `thinking`
    /// content chunk. Its inner items are [`WirePart::Text`] chunks.
    Thinking {
        /// The reasoning text chunks, in order.
        thinking: Vec<WirePart>,
    },
    /// An inline image. The url is a `data:{media type};base64,{bytes}`
    /// URI, the dialect also accepts remote `http(s)` urls, but core
    /// carries images inline, so rhema only ever sends data URIs.
    ImageUrl {
        /// The image location, wrapped in the dialect's `image_url` object.
        image_url: WireImageUrl,
    },
}

/// The `image_url` object of a [`WirePart::ImageUrl`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WireImageUrl {
    /// The image URL; rhema sends only `data:` URIs.
    pub url: String,
}

/// One message on the wire. A single wire message carries either a
/// `content` (a joined text string, or a parts array for a user turn with
/// images), or an assistant's `tool_calls`, or a tool result's
/// `tool_call_id`, exactly one of the three is set by the mapper.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WireMessage {
    /// `"system"`, `"user"`, `"assistant"`, or `"tool"`.
    pub role: String,
    /// The turn's content: the joined text as a bare string, or, only
    /// when a user turn carries images, one part per content block.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content: Option<WireContent>,
    /// The assistant's requested tool calls, when any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<WireToolCall>>,
    /// The reasoning that led to this assistant turn, replayed verbatim
    /// from history: DeepSeek-style servers continue the chain of thought
    /// across tool calls instead of re-deriving it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
    /// The same trace where a dialect spells it `reasoning` (OpenRouter).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    /// The answered call's id, on `role: "tool"` messages.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

/// A tool call inside assistant history: id and name round-trip verbatim,
/// arguments as their JSON text.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WireToolCall {
    /// The call's correlation id, echoed from history.
    pub id: String,
    /// Always `"function"`.
    #[serde(rename = "type")]
    pub kind: String,
    /// The called function.
    pub function: WireFunctionCall,
}

/// The `function` object of a history [`WireToolCall`].
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WireFunctionCall {
    /// Name of the called tool.
    pub name: String,
    /// Call arguments as their JSON text.
    pub arguments: String,
}

/// A `tools[]` entry.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WireTool {
    /// Always `"function"`.
    #[serde(rename = "type")]
    pub kind: String,
    /// The advertised function.
    pub function: WireFunctionSpec,
}

/// The function a [`WireTool`] advertises.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WireFunctionSpec {
    /// Name the model uses to call the tool.
    pub name: String,
    /// What the tool does.
    pub description: String,
    /// The tool's argument schema, passed through verbatim.
    pub parameters: Value,
}

// --- Response wire types (deserialize) ---

/// One streamed `chat.completion.chunk`, or the error object a server
/// sends in place of one when the call fails mid-stream.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct ChatCompletionChunk {
    /// Chunk deltas; empty on the usage-only final chunk.
    #[serde(default)]
    pub choices: Vec<WireChoice>,
    /// Token accounting; only on the final chunk, and only when the server
    /// honors `stream_options.include_usage`.
    #[serde(default)]
    pub usage: Option<WireUsage>,
    /// The Copilot proxy's own bill for the call. Other OpenAI-shaped
    /// servers omit it.
    #[serde(default)]
    pub copilot_usage: Option<WireCopilotUsage>,
    /// The server's error detail, on a stream aborted by a failure: the
    /// chunk body is the whole `{"error": {...}}` wrapper, so this field
    /// holds the detail directly.
    #[serde(default)]
    pub error: Option<WireErrorDetail>,
}

/// One choice of a chunk; compatible servers send exactly one per content
/// chunk, the usage chunk sends none.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct WireChoice {
    /// The piece generated since the last chunk, when any.
    #[serde(default)]
    pub delta: Option<WireDelta>,
    /// Why generation stopped; `null` on every chunk but the last content
    /// one.
    #[serde(default)]
    pub finish_reason: Option<String>,
}

/// The `delta` object of a [`WireChoice`]. Fields beyond `content`,
/// `tool_calls`, and `reasoning_content` (role echoes, unknown extras) are
/// ignored.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct WireDelta {
    /// A piece of assistant text. Mistral's dialect types this as a
    /// string or an array of content chunks (text and thinking); both
    /// arms are read.
    #[serde(default)]
    pub content: Option<WireDeltaContent>,
    /// A piece of the model's reasoning trace (the DeepSeek/GLM
    /// convention, served by most thinking models on OpenAI-shaped
    /// endpoints). Emitted as [`Event::ThinkingDelta`], never assembled
    /// into the message.
    #[serde(default)]
    pub reasoning_content: Option<String>,
    /// The same trace where a dialect spells it `reasoning` (OpenRouter).
    #[serde(default)]
    pub reasoning: Option<String>,
    /// Tool-call fragments, keyed by their `index`.
    #[serde(default)]
    pub tool_calls: Option<Vec<WireToolCallDelta>>,
}

/// A delta's `content`: the usual bare string, or the content-chunk
/// array a reasoning model sends.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum WireDeltaContent {
    /// The OpenAI-style bare text piece.
    Text(String),
    /// One or more typed chunks, in stream order.
    Parts(Vec<WireDeltaPartValue>),
}

/// One item of a content-chunk array. Mistral's thinking inners may be
/// bare strings, so both arms are accepted.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum WireDeltaPartValue {
    /// A bare text piece.
    Text(String),
    /// A typed chunk.
    Part(WireDeltaPart),
}

/// One content chunk. `type` discriminates: `text` carries `text`,
/// `thinking` carries nested `thinking` items. Unknown chunk types are
/// ignored rather than failing the stream.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct WireDeltaPart {
    /// The chunk's discriminator (`text`, `thinking`, ...).
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    /// Visible text, on a `text` chunk.
    #[serde(default)]
    pub text: Option<String>,
    /// Reasoning items, on a `thinking` chunk.
    #[serde(default)]
    pub thinking: Option<Vec<WireDeltaPartValue>>,
}

/// One tool-call fragment of a [`WireDelta`]. The first fragment of an
/// index carries `id` and the function `name`; continuation fragments carry
/// only argument text, never assume both arrive together.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct WireToolCallDelta {
    /// Which call of the message this fragment belongs to. Optional
    /// because some servers leave it out, and a fragment that defaulted
    /// to `0` would fold every call of the message into the first.
    #[serde(default)]
    pub index: Option<u32>,
    /// The call's correlation id, on the first fragment.
    #[serde(default)]
    pub id: Option<String>,
    /// Name and argument pieces, when the fragment carries any.
    #[serde(default)]
    pub function: Option<WireFunctionDelta>,
}

/// The `function` object of a [`WireToolCallDelta`].
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct WireFunctionDelta {
    /// The tool's name, on the first fragment.
    #[serde(default)]
    pub name: Option<String>,
    /// A piece of the arguments JSON text. Mistral also sends a whole
    /// object; it is re-serialized so the assembler still concatenates
    /// text fragments.
    #[serde(default, deserialize_with = "string_or_json_text")]
    pub arguments: Option<String>,
}

/// Reads an optional string, turning a whole JSON value (Mistral's
/// object-typed `arguments`) into its text so fragment concatenation
/// keeps working.
fn string_or_json_text<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    Ok(value.map(|value| match value {
        Value::String(text) => text,
        other => serde_json::to_string(&other).unwrap_or_default(),
    }))
}

/// The `copilot_usage` object the Copilot proxy adds to a response.
/// The official CLI bills from it, so its `total_nano_aiu` is the
/// authoritative cost of the call.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct WireCopilotUsage {
    /// The call's cost in nano-AI units. One US dollar is 100 billion
    /// nano-AI units.
    #[serde(default, alias = "totalNanoAiu")]
    pub total_nano_aiu: Option<f64>,
}

impl WireCopilotUsage {
    /// The billed amount in US dollars, when the field is present and
    /// finite. Zero is a real answer (a free call), not absence.
    pub fn cost_usd(&self) -> Option<f64> {
        self.total_nano_aiu
            .filter(|nano| nano.is_finite() && *nano >= 0.0)
            .map(|nano| nano / 100_000_000_000.0)
    }
}

/// The `usage` object of the final chunk.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct WireUsage {
    /// Prompt tokens billed.
    #[serde(default)]
    pub prompt_tokens: Option<u32>,
    /// Completion tokens billed.
    #[serde(default)]
    pub completion_tokens: Option<u32>,
    /// Prompt cache accounting, when the server reports it.
    #[serde(default)]
    pub prompt_tokens_details: Option<WirePromptTokensDetails>,
    /// DeepSeek names its KV-cache split at the top level: the prompt
    /// subset served from the cache, and the subset that missed it. Both
    /// are included in `prompt_tokens`.
    #[serde(default)]
    pub prompt_cache_hit_tokens: Option<u32>,
    /// The prompt subset that missed the cache.
    #[serde(default)]
    pub prompt_cache_miss_tokens: Option<u32>,
}

/// The `prompt_tokens_details` object of a [`WireUsage`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct WirePromptTokensDetails {
    /// Prompt subset served from the server's prompt cache.
    #[serde(default)]
    pub cached_tokens: Option<u32>,
}

/// The `error` object of a non-2xx response body, or of a mid-stream error
/// chunk: `{"error": {"code": ..., "message": ..., "type": ...}}`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct WireErrorBody {
    /// The error detail, when the body has the documented shape.
    #[serde(default)]
    pub error: Option<WireErrorDetail>,
}

/// OpenAI-style error detail. The `code` is a number on HTTP errors but a
/// string on some servers' mid-stream ones, so it is kept uninterpreted;
/// only `message` is ever surfaced.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct WireErrorDetail {
    /// Number or string error code, per the shape above.
    #[serde(default)]
    pub code: Option<Value>,
    /// Human-readable description.
    #[serde(default)]
    pub message: Option<String>,
    /// OpenAI-style error type (e.g. `invalid_request_error`).
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
}

impl WireErrorBody {
    /// The body's best human-readable message, falling back to the raw body
    /// when it does not have the documented shape.
    pub fn message(&self, raw: &str) -> String {
        self.error
            .as_ref()
            .and_then(|e| e.message.clone())
            .unwrap_or_else(|| raw.to_owned())
    }
}

// --- ListModels: wire -> normalized ---

/// Normalizes a `GET {base}/models` page into the shared model rows. The
/// generic listing guarantees only `data[].id`: `name`, `description`, and
/// `context_length` are read when present, everything else is defaulted,
/// and entries without a usable id are dropped.
pub fn normalize_models(page: &serde_json::Value) -> Vec<ModelCard> {
    let entries = page
        .get("data")
        .and_then(|value| value.as_array())
        .cloned()
        .unwrap_or_default();
    entries
        .iter()
        .filter_map(|entry| {
            let id = entry.get("id")?.as_str()?.to_owned();
            let text = |key: &str| {
                entry
                    .get(key)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            };
            Some(ModelCard {
                id,
                display_name: text("name"),
                description: text("description"),
                input_token_limit: entry.get("context_length").and_then(Value::as_u64),
                // The generic listing reports one shared context window and
                // no per-direction output ceiling.
                output_token_limit: None,
                // Every listed model is offered through chat completions.
                supports_vision: None,
                supports_chat: true,
                // The generic listing carries no prices; adapters with a
                // richer catalog map their own.
                pricing: None,
                family: None,
                release_date: None,
                reasoning_levels: Vec::new(),
            })
        })
        .collect()
}

// --- Allowance: the DeepSeek balance endpoint -> normalized ---

/// The `GET /user/balance` response of DeepSeek, the one account
/// endpoint this adapter knows.
#[derive(Debug, Default, Deserialize)]
pub struct WireBalance {
    /// One entry per currency the account holds.
    #[serde(default)]
    pub balance_infos: Vec<WireBalanceInfo>,
}

/// One currency's balance of a [`WireBalance`].
#[derive(Debug, Default, Deserialize)]
pub struct WireBalanceInfo {
    /// The ISO code: `"USD"`, `"CNY"`.
    #[serde(default)]
    pub currency: String,
    /// The total balance, as a decimal string.
    #[serde(default)]
    pub total_balance: String,
}

/// The account's prepaid balance, the first currency entry winning,
/// the account charges in one. `None` when the body lists no parseable
/// balance.
pub fn allowance(balance: &WireBalance) -> Option<Allowance> {
    let info = balance.balance_infos.first()?;
    let total: f64 = info.total_balance.parse().ok()?;
    let amount = match info.currency.as_str() {
        "USD" => format!("${total:.2}"),
        "CNY" => format!("¥{total:.2}"),
        other => format!("{total:.2} {other}"),
    };
    Some(Allowance {
        amount,
        kind: String::new(),
    })
}

/// Whether the model is a text chat model. A generic server serves
/// whatever is loaded into it, embedding, reranking, and speech models
/// behind the same `/models` page as the chat models, and only the ids
/// tell them apart; those are excluded.
pub fn is_text(model: &ModelCard) -> bool {
    const NON_TEXT: [&str; 8] = [
        "embed",
        "rerank",
        "whisper",
        "tts",
        "asr",
        "audio",
        "transcribe",
        "moderation",
    ];
    !NON_TEXT.iter().any(|marker| model.id.contains(marker))
}

// --- Mapping: ModelRequest -> wire ---

/// Builds the chat-completions request body for `req`. The model is passed
/// through verbatim and nothing is validated: the server owns rejection.
/// The request the dialect sends: the shared chat-completions
/// vocabulary, with the effort and reasoning-replay spelled per dialect.
///
/// `req` is expected to be normalized: [`ModelRequest::normalized`] has
/// already folded any [`Role::System`] messages into [`ModelRequest::system`].
pub fn request_body(req: &ModelRequest, dialect: &Dialect) -> ChatCompletionRequest {
    request_body_with(req, dialect, None)
}

/// [`request_body`] with the request-root `provider` object an
/// aggregator reads, OpenRouter's upstream routing. `None` leaves the
/// field off the body.
pub fn request_body_with(
    req: &ModelRequest,
    dialect: &Dialect,
    upstream: Option<&Value>,
) -> ChatCompletionRequest {
    let mut messages: Vec<WireMessage> = Vec::new();
    if let Some(system) = req.system.as_deref().filter(|s| !s.trim().is_empty()) {
        messages.push(WireMessage {
            role: "system".into(),
            content: Some(WireContent::Text(system.to_owned())),
            reasoning_content: None,
            reasoning: None,
            tool_calls: None,
            tool_call_id: None,
        });
    }
    for message in &req.messages {
        match message.role {
            Role::System => {
                // `ModelRequest::normalized` folds these into `system`
                // upstream. A caller that skipped it still gets the text
                // on the wire: a debug panic never fires in release, and
                // the system turn would vanish there without a trace.
                if let Some(content) = parts_of(message) {
                    messages.push(WireMessage {
                        role: "system".into(),
                        content: Some(content),
                        reasoning_content: None,
                        reasoning: None,
                        tool_calls: None,
                        tool_call_id: None,
                    });
                }
            }
            Role::User => {
                if let Some(content) = parts_of(message) {
                    messages.push(WireMessage {
                        role: "user".into(),
                        content: Some(content),
                        reasoning_content: None,
                        reasoning: None,
                        tool_calls: None,
                        tool_call_id: None,
                    });
                }
                messages.extend(tool_results_of(message));
            }
            Role::Assistant => {
                let text = joined_texts(message);
                let calls: Vec<WireToolCall> = message
                    .content
                    .iter()
                    .filter_map(|content| match content {
                        Content::ToolCall(call) => Some(WireToolCall {
                            id: call.id.clone(),
                            kind: "function".into(),
                            function: WireFunctionCall {
                                name: call.name.clone(),
                                arguments: arguments_text(&call.args),
                            },
                        }),
                        _ => None,
                    })
                    .collect();
                // The reasoning that led to the calls, replayed in order:
                // the blocks must match what the model generated. The key
                // it rides on is dialect property, servers that reject
                // the field get nothing.
                let replay = || -> Option<String> {
                    let reasoning = message
                        .content
                        .iter()
                        .filter_map(|content| match content {
                            Content::ToolCall(call) => call
                                .provider_data
                                .get("reasoning")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                            _ => None,
                        })
                        .collect::<Vec<String>>()
                        .join("\n\n");
                    (!reasoning.is_empty()).then_some(reasoning)
                };
                let replayed = replay().or_else(|| {
                    dialect.reasoning_is_opaque.then(|| {
                        message
                            .annotations
                            .get(OPAQUE_REASONING_ANNOTATION)
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })?
                });
                let (reasoning_content, reasoning) = match dialect.assistant_reasoning_key {
                    Some("reasoning_content") => (replayed.clone(), None),
                    Some(_) => (None, replayed.clone()),
                    None => (None, None),
                };
                // Mistral's assistant schema forbids `reasoning_content`;
                // its chain of thought rides in `content` as a structured
                // `thinking` chunk ahead of the visible text instead.
                let content = match replayed.filter(|_| dialect.replays_reasoning_as_thinking) {
                    Some(reasoning) => {
                        let mut parts = vec![WirePart::Thinking {
                            thinking: vec![WirePart::Text { text: reasoning }],
                        }];
                        if !text.is_empty() {
                            parts.push(WirePart::Text { text });
                        }
                        Some(WireContent::Parts(parts))
                    }
                    None => (!text.is_empty()).then_some(WireContent::Text(text)),
                };
                // Servers reject an assistant message with neither content
                // nor tool_calls.
                if content.is_some() || !calls.is_empty() {
                    messages.push(WireMessage {
                        role: "assistant".into(),
                        content,
                        tool_calls: (!calls.is_empty()).then_some(calls),
                        reasoning_content,
                        reasoning,
                        tool_call_id: None,
                    });
                }
                messages.extend(tool_results_of(message));
            }
            Role::Tool => {
                // The tool role carries only results; stray text blocks have
                // no wire home and are dropped.
                messages.extend(tool_results_of(message));
            }
        }
    }

    let tools = (!req.tools.is_empty()).then(|| {
        req.tools
            .iter()
            .map(|spec| WireTool {
                kind: "function".into(),
                function: WireFunctionSpec {
                    name: spec.name.clone(),
                    description: spec.description.clone(),
                    parameters: spec.parameters.clone(),
                },
            })
            .collect()
    });

    ChatCompletionRequest {
        model: req.params.model.clone(),
        messages,
        tools,
        stream: true,
        stream_options: dialect.sends_stream_options.then_some(WireStreamOptions {
            include_usage: true,
        }),
        temperature: req.params.temperature,
        top_p: req.params.top_p,
        max_tokens: req.params.max_tokens,
        stop: req.params.stop.clone(),
        cache_control: (dialect.automatic_cache_control)(&req.params.model),
        session_id: dialect
            .sends_session_id
            .then(|| req.params.session_id.clone())
            .flatten(),
        prompt_cache_key: dialect
            .sends_prompt_cache_key
            .chat()
            .then(|| req.params.session_id.clone())
            .flatten(),
        upstream: (dialect.upstream_field == UpstreamField::Provider)
            .then(|| upstream.cloned())
            .flatten(),
        provider_options: (dialect.upstream_field == UpstreamField::GatewayOptions)
            .then(|| upstream.map(|value| serde_json::json!({ "gateway": value })))
            .flatten(),
        effort: effort_field(req.params.thinking, dialect),
    }
}

/// The dialect's effort field: one entry, keyed the way the server
/// family spells it (`reasoning_effort` for OpenAI shapes, `reasoning`
/// for OpenRouter), holding the wire spelling of the level.
fn effort_field(
    thinking: ThinkingEffort,
    dialect: &Dialect,
) -> std::collections::BTreeMap<String, Value> {
    (dialect.reasoning_effort)(thinking)
        .map(|value| BTreeMap::from([(dialect.effort_key.to_owned(), value)]))
        .unwrap_or_default()
}

/// The OpenAI-shaped wire spelling of a thinking level, under the
/// dialect's [`Dialect::effort_key`]; `None` sends nothing and the
/// server's default stands.
pub fn reasoning_effort_value(thinking: ThinkingEffort) -> Option<Value> {
    match thinking {
        ThinkingEffort::Default => None,
        ThinkingEffort::Minimal => Some(Value::String("minimal".to_owned())),
        ThinkingEffort::Low => Some(Value::String("low".to_owned())),
        ThinkingEffort::Medium => Some(Value::String("medium".to_owned())),
        ThinkingEffort::High => Some(Value::String("high".to_owned())),
        ThinkingEffort::Max => Some(Value::String("max".to_owned())),
    }
}

/// The user turn's content: a parts array, one part per content block in
/// order, when the turn carries any [`Content::Image`], else the bare
/// joined text. Text-only turns must stay byte-identical on the wire:
/// strict servers predate the parts shape. Tool blocks keep their own wire
/// messages and never become parts.
fn parts_of(message: &Message) -> Option<WireContent> {
    let has_images = message
        .content
        .iter()
        .any(|content| matches!(content, Content::Image(_)));
    if !has_images {
        let text = joined_texts(message);
        return (!text.is_empty()).then_some(WireContent::Text(text));
    }
    Some(WireContent::Parts(
        message
            .content
            .iter()
            .filter_map(|content| match content {
                Content::Text(text) => Some(WirePart::Text { text: text.clone() }),
                Content::Image(image) => Some(match image.base64() {
                    Ok(data) => WirePart::ImageUrl {
                        image_url: WireImageUrl {
                            url: format!("data:{};base64,{data}", image.media_type.as_str()),
                        },
                    },
                    Err(_) => WirePart::Text {
                        text: image.unavailable_note(),
                    },
                }),
                // A user turn carries text and images; anything else
                // has no part shape on this wire.
                _ => None,
            })
            .collect(),
    ))
}

/// The text blocks of a message, joined by a blank line.
pub(crate) fn joined_texts(message: &Message) -> String {
    message
        .content
        .iter()
        .filter_map(|content| match content {
            Content::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// One result block's wire messages: the `role: "tool"` message the API
/// requires, then, when the result carries images, one `role: "user"`
/// turn delivering them, since a tool message accepts text parts only
/// and the images must not vanish. The turn's text names the call the
/// images answer, so the model reads the pair as one result; every
/// OpenAI-dialect server takes `image_url` parts on a user message,
/// which is the same shape a pasted image already rides.
fn tool_results_of(message: &Message) -> impl Iterator<Item = WireMessage> + '_ {
    message
        .content
        .iter()
        .filter_map(|content| match content {
            Content::ToolResult(result) => Some(result_wire_messages(result)),
            _ => None,
        })
        .flatten()
}

/// One result's wire messages, in order: the tool message, then the
/// image turn when the result staged any.
fn result_wire_messages(result: &ToolResult) -> Vec<WireMessage> {
    let mut messages = vec![WireMessage {
        role: "tool".into(),
        content: Some(WireContent::Text(result.content.clone())),
        reasoning_content: None,
        reasoning: None,
        tool_calls: None,
        tool_call_id: Some(result.id.clone()),
    }];
    if result.images.is_empty() {
        return messages;
    }
    let mut parts = vec![WirePart::Text {
        text: format!(
            "[{} image(s) returned by tool call {}]",
            result.images.len(),
            result.id
        ),
    }];
    parts.extend(result.images.iter().map(|image| match image.base64() {
        Ok(data) => WirePart::ImageUrl {
            image_url: WireImageUrl {
                url: format!("data:{};base64,{data}", image.media_type.as_str()),
            },
        },
        Err(_) => WirePart::Text {
            text: image.unavailable_note(),
        },
    }));
    messages.push(WireMessage {
        role: "user".into(),
        content: Some(WireContent::Parts(parts)),
        reasoning_content: None,
        reasoning: None,
        tool_calls: None,
        tool_call_id: None,
    });
    messages
}

/// Call arguments as their JSON text; a `null` payload becomes `{}`.
pub(crate) fn arguments_text(args: &Value) -> String {
    if args.is_null() {
        "{}".to_owned()
    } else {
        args.to_string()
    }
}

// --- Mapping: wire chunks -> ModelOutput / events ---

/// One streamed tool call being assembled across fragments.
#[derive(Debug, Default)]
struct PartialCall {
    id: Option<String>,
    name: Option<String>,
    arguments: String,
    started: bool,
    /// The reasoning streamed since the previous call or segment: the
    /// chain of thought that led to this tool request, replayed so the
    /// model continues where it left off.
    reasoning: String,
}

/// Assembles streamed chunks into the final [`ModelOutput`], emitting
/// streaming events as deltas arrive.
///
/// `finish_reason` and `usage` may arrive on separate chunks (the dialect
/// sends a `delta: {}` chunk with the reason, then a choices-less usage
/// chunk); the last value seen wins. When the assembled message contains
/// tool calls, the effective stop reason is
/// [`StopReason::ToolUse`] regardless of the wire value.
#[derive(Debug)]
pub struct ChunkAssembler {
    /// The assistant text streamed so far. One buffer, not one entry per
    /// chunk: a chunk boundary is a transport artifact, and a per-chunk
    /// part list would be replayed next turn as `token\n\ntoken`, the
    /// model then mimics that shredded format in its own replies.
    text: String,
    /// The reasoning streamed since the last tool call began; claimed by
    /// the next call's first fragment.
    reasoning: String,
    calls: BTreeMap<u32, PartialCall>,
    finish_reason: Option<String>,
    usage: Usage,
    /// The dialect's malformed-arguments wrapper key.
    args_key: &'static str,
    /// Whether reasoning pieces stay out of the event stream and only
    /// accumulate for replay (SubQ's encrypted reasoning).
    reasoning_is_opaque: bool,
}

impl ChunkAssembler {
    /// An assembler that has seen no chunks, wrapping malformed
    /// arguments under `dialect`'s key.
    pub fn new(dialect: &Dialect) -> Self {
        Self {
            args_key: dialect.args_key,
            reasoning_is_opaque: dialect.reasoning_is_opaque,
            ..Self::with_defaults()
        }
    }

    /// The field-default assembler, before a dialect's key is known.
    fn with_defaults() -> Self {
        Self {
            text: String::new(),
            reasoning: String::new(),
            calls: BTreeMap::new(),
            finish_reason: None,
            usage: Usage::default(),
            args_key: OPENAI_COMPATIBLE.args_key,
            reasoning_is_opaque: false,
        }
    }

    /// Feeds one chunk, emitting its streaming events. Fails with
    /// [`ProviderError::Api`] when the chunk is the server's mid-stream
    /// error object.
    ///
    /// # Errors
    ///
    /// Fails with [`ProviderError::Api`] (no status) when the chunk is
    /// the server's mid-stream error.
    pub fn push(
        &mut self,
        chunk: ChatCompletionChunk,
        sink: &mut dyn EventSink,
    ) -> Result<(), ProviderError> {
        if let Some(error) = &chunk.error {
            return Err(ProviderError::Api {
                message: error
                    .message
                    .clone()
                    .unwrap_or_else(|| "mid-stream error".to_owned()),
                status: None,
            });
        }
        if let Some(cost) = chunk
            .copilot_usage
            .as_ref()
            .and_then(WireCopilotUsage::cost_usd)
        {
            self.usage.cost_usd = Some(cost);
        }
        if let Some(usage) = chunk.usage {
            // A server may split its tally across chunks, prompt tokens
            // on one and completion tokens on the next: a field the
            // chunk leaves out keeps what an earlier chunk reported
            // rather than zeroing it.
            if let Some(tokens) = usage.prompt_tokens {
                self.usage.input_tokens = tokens;
            }
            if let Some(tokens) = usage.completion_tokens {
                self.usage.output_tokens = tokens;
            }
            if let Some(tokens) = usage
                .prompt_tokens_details
                .and_then(|details| details.cached_tokens)
                .or(usage.prompt_cache_hit_tokens)
            {
                self.usage.cached_input_tokens = tokens;
            }
            // OpenAI-shaped wires carry usage only on the final chunk,
            // so this fires once, right before `StepEnd` says the same.
            sink.emit(Event::Usage(self.usage));
        }
        for choice in chunk.choices {
            if let Some(reason) = choice.finish_reason {
                self.finish_reason = Some(reason);
            }
            let Some(delta) = choice.delta else {
                continue;
            };
            let reasoning_piece = delta
                .reasoning_content
                .or(delta.reasoning)
                .filter(|text| !text.is_empty());
            if let Some(text) = reasoning_piece {
                self.push_reasoning(&text, sink);
            }
            if let Some(content) = delta.content {
                self.push_content(content, sink);
            }
            for fragment in delta.tool_calls.into_iter().flatten() {
                self.push_fragment(fragment, sink);
            }
        }
        Ok(())
    }

    /// Folds one delta's content, walking typed chunks in stream order
    /// so text and reasoning interleave exactly as the server sent them.
    fn push_content(&mut self, content: WireDeltaContent, sink: &mut dyn EventSink) {
        match content {
            WireDeltaContent::Text(text) => self.push_text(&text, sink),
            WireDeltaContent::Parts(parts) => {
                for part in parts {
                    self.push_content_part(part, sink, false);
                }
            }
        }
    }

    /// Folds one content chunk. `reasoning` marks the nested thinking
    /// walk, whose text chunks are reasoning rather than visible output.
    fn push_content_part(
        &mut self,
        part: WireDeltaPartValue,
        sink: &mut dyn EventSink,
        reasoning: bool,
    ) {
        match part {
            WireDeltaPartValue::Text(text) => {
                if reasoning {
                    self.push_reasoning(&text, sink);
                } else {
                    self.push_text(&text, sink);
                }
            }
            WireDeltaPartValue::Part(part) => {
                let thinking = part.kind.as_deref() == Some("thinking");
                if let Some(text) = part.text.as_deref() {
                    if thinking || reasoning {
                        self.push_reasoning(text, sink);
                    } else {
                        self.push_text(text, sink);
                    }
                }
                for inner in part.thinking.into_iter().flatten() {
                    self.push_content_part(inner, sink, thinking || reasoning);
                }
            }
        }
    }

    /// Emits and accumulates one visible text piece.
    fn push_text(&mut self, text: &str, sink: &mut dyn EventSink) {
        if text.is_empty() {
            return;
        }
        sink.emit(Event::TextDelta(text));
        self.text.push_str(text);
    }

    /// Emits and accumulates one reasoning piece.
    fn push_reasoning(&mut self, text: &str, sink: &mut dyn EventSink) {
        if text.is_empty() {
            return;
        }
        if !self.reasoning_is_opaque {
            sink.emit(Event::ThinkingDelta(text));
        }
        self.reasoning.push_str(text);
    }

    /// Folds one tool-call fragment: the index's first fragment announces
    /// the call, every fragment with argument text feeds the args deltas.
    fn push_fragment(&mut self, fragment: WireToolCallDelta, sink: &mut dyn EventSink) {
        // A server that omits the index still names each fragment by
        // call id: reuse the call that id already owns, else open the
        // next one. A fragment with neither id nor index continues the
        // last call seen, which is how continuation fragments arrive.
        let intended = fragment
            .id
            .as_deref()
            .filter(|id| !id.is_empty() && *id != "null");
        let index = fragment.index.unwrap_or_else(|| match intended {
            Some(id) => self
                .calls
                .iter()
                .find(|(_, call)| call.id.as_deref() == Some(id))
                .map(|(index, _)| *index)
                .unwrap_or_else(|| self.next_index()),
            None => self.calls.keys().next_back().copied().unwrap_or(0),
        });
        // Reasoning streamed since the last fragment led to this call,
        // claimed by its first fragment, appended when interleaved.
        let pending_reasoning = std::mem::take(&mut self.reasoning);
        let partial = self.calls.entry(index).or_default();
        if !partial.started {
            partial.started = true;
            partial.reasoning = pending_reasoning;
            let id = fragment
                .id
                .filter(|id| !id.is_empty() && id != "null")
                .unwrap_or_else(|| format!("call_{index}"));
            let name = fragment
                .function
                .as_ref()
                .and_then(|function| function.name.as_deref())
                .filter(|name| !name.is_empty())
                .unwrap_or_default()
                .to_owned();
            partial.id = Some(id.clone());
            partial.name = Some(name.clone());
            sink.emit(Event::ToolCallStart {
                id: &id,
                name: &name,
            });
        } else if !pending_reasoning.is_empty() {
            partial.reasoning.push_str(&pending_reasoning);
        }
        if let Some(piece) = fragment
            .function
            .and_then(|function| function.arguments)
            .filter(|piece| !piece.is_empty())
        {
            // A stray fragment with no start behind it synthesizes the
            // id the start path would have used.
            let id = partial
                .id
                .clone()
                .unwrap_or_else(|| format!("call_{index}"));
            sink.emit(Event::ToolCallArgsDelta {
                id: &id,
                delta: &piece,
            });
            partial.arguments.push_str(&piece);
        }
    }

    /// The index a call opened without one lands on.
    fn next_index(&self) -> u32 {
        self.calls
            .keys()
            .next_back()
            .map_or(0, |last| last.saturating_add(1))
    }

    /// Consumes the assembler into the final output. The message is always
    /// `Role::Assistant`: the streamed text as one part (chunk boundaries
    /// are transport artifacts), then tool calls in ascending index order;
    /// an empty stream yields an empty content list, not an error.
    /// Whether any content arrived at all, text, reasoning, or a call
    /// fragment. An empty stream is the documented empty answer; a
    /// stream with content and no terminal chunk is a truncation.
    pub fn saw_content(&self) -> bool {
        !self.text.is_empty() || !self.reasoning.is_empty() || !self.calls.is_empty()
    }

    /// Whether a chunk carried a `finish_reason`: the terminal proof
    /// this wire has (its `[DONE]` follows anyway), the drain checks
    /// it before standing the assembled output up as a result.
    pub fn has_finish_reason(&self) -> bool {
        self.finish_reason.is_some()
    }

    /// The assembled output: the buffered text, the named calls in
    /// their chunk order (a nameless fragment is dropped, no half-call
    /// rides the transcript), and the stop reason the final chunk
    /// named.
    pub fn finish(self) -> ModelOutput {
        let mut content: Vec<Content> = Vec::new();
        if !self.text.is_empty() {
            content.push(Content::Text(self.text));
        }
        // A text-only turn claims no tool call to carry its reasoning,
        // so an opaque-reasoning dialect keeps the encrypted string on
        // the message's annotations for the next request to replay.
        let mut annotations = BTreeMap::new();
        if self.reasoning_is_opaque && !self.reasoning.is_empty() {
            annotations.insert(
                OPAQUE_REASONING_ANNOTATION.to_owned(),
                Value::String(self.reasoning.clone()),
            );
        }
        let mut has_calls = false;
        for (index, partial) in self.calls {
            // A name that never arrived leaves no callable tool: the
            // transcript must not carry a half-call, and it must not
            // force a ToolUse verdict the message cannot back, the
            // sibling adapters' rule.
            if partial.name.as_deref().map(str::is_empty).unwrap_or(true) {
                continue;
            }
            has_calls = true;
            let provider_data = if partial.reasoning.is_empty() {
                Value::Null
            } else {
                serde_json::json!({ "reasoning": partial.reasoning })
            };
            content.push(Content::ToolCall(ToolCall {
                id: partial.id.unwrap_or_else(|| format!("call_{index}")),
                name: partial.name.unwrap_or_default(),
                args: parse_args(&partial.arguments, self.args_key),
                provider_data,
            }));
        }
        ModelOutput {
            message: Message {
                annotations,
                role: Role::Assistant,
                content,
            },
            stop_reason: stop_reason(self.finish_reason.as_deref(), has_calls),
            usage: self.usage,
        }
    }
}

/// Parses a call's assembled arguments text; an empty payload is `{}` and
/// an unparseable one wraps under [`WRAPPED_ARGS_KEY`] so the turn survives.
pub(crate) fn parse_args(raw: &str, args_key: &'static str) -> Value {
    if raw.trim().is_empty() {
        return Value::Object(serde_json::Map::new());
    }
    serde_json::from_str(raw).unwrap_or_else(|_| serde_json::json!({ args_key: raw }))
}

/// Maps the wire `finish_reason` onto rhema-core's stop reason; any tool
/// call in the assembled message wins as [`StopReason::ToolUse`], the same
/// rule as the sibling adapters.
fn stop_reason(finish_reason: Option<&str>, has_calls: bool) -> StopReason {
    if has_calls {
        return StopReason::ToolUse;
    }
    match finish_reason {
        None | Some("") | Some("stop") => StopReason::EndTurn,
        // "function" is the pre-tool_calls legacy reason some servers and
        // old models still emit.
        Some("tool_calls") | Some("function") => StopReason::ToolUse,
        Some("length") => StopReason::MaxTokens,
        // "content_filter" and every provider-specific reason land here.
        Some(other) => StopReason::Other(other.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_chat_cache_routing_key_follows_the_dialect_route() {
        let mut req = ModelRequest {
            system: None,
            messages: vec![Message::text(Role::User, "go")],
            tools: vec![],
            params: ChatParams::new("mistral-large-latest"),
        };
        req.params.session_id = Some("20261120120000-00".into());
        let body = serde_json::to_value(request_body(&req, &OPENAI)).expect("serializes");
        assert_eq!(body["prompt_cache_key"], "20261120120000-00");
        let body =
            serde_json::to_value(request_body(&req, &OPENAI_COMPATIBLE)).expect("serializes");
        assert!(body.get("prompt_cache_key").is_none());
        // No conversation named, nothing sent even where the route takes it.
        let mut bare = ModelRequest {
            system: None,
            messages: vec![Message::text(Role::User, "go")],
            tools: vec![],
            params: ChatParams::new("mistral-large-latest"),
        };
        bare.params.session_id = None;
        let body = serde_json::to_value(request_body(&bare, &OPENAI)).expect("serializes");
        assert!(body.get("prompt_cache_key").is_none());
    }

    use super::*;
    use rhema_core::event::Event;
    use rhema_core::message::{Image, ImageMediaType};
    use rhema_core::request::{ChatParams, ToolSpec};
    use rhema_core::tool::ToolResult;
    use serde_json::json;

    /// Records events as their debug strings; `Event` borrows, so this keeps
    /// the assertions format-based.
    struct Collector(Vec<String>);

    impl Collector {
        fn new() -> Self {
            Self(Vec::new())
        }
    }

    impl EventSink for Collector {
        fn emit(&mut self, event: Event<'_>) {
            self.0.push(format!("{event:?}"));
        }
    }

    fn chunk(json: &str) -> ChatCompletionChunk {
        serde_json::from_str(json).expect("chunk fixture parses")
    }

    #[test]
    fn request_body_maps_roles_tools_and_params() {
        let req = ModelRequest {
            system: Some("be terse".into()),
            messages: vec![
                Message::text(Role::User, "list files"),
                Message {
                    annotations: Default::default(),
                    role: Role::Assistant,
                    content: vec![
                        Content::Text("checking".into()),
                        Content::ToolCall(ToolCall {
                            id: "call_0".into(),
                            name: "list_dir".into(),
                            args: json!({ "path": "." }),
                            provider_data: Value::Null,
                        }),
                    ],
                },
                Message {
                    annotations: Default::default(),
                    role: Role::Tool,
                    content: vec![Content::ToolResult(ToolResult::success(
                        "call_0",
                        "[\"src\"]",
                    ))],
                },
                Message::text(Role::User, "thanks"),
            ],
            tools: vec![ToolSpec::new(
                "list_dir",
                "lists a directory",
                json!({ "type": "object", "properties": { "path": { "type": "string" } } }),
            )],
            params: ChatParams {
                model: "gpt-4o-mini".into(),
                temperature: Some(0.2),
                top_p: Some(0.9),
                max_tokens: Some(256),
                stop: vec!["STOP".into()],
                thinking: ThinkingEffort::Default,
                session_id: None,
            },
        };

        let json =
            serde_json::to_value(request_body(&req, &OPENAI_COMPATIBLE)).expect("body serializes");

        assert_eq!(json["model"], "gpt-4o-mini");
        assert_eq!(json["stream"], json!(true));
        assert_eq!(json["stream_options"]["include_usage"], json!(true));
        assert_eq!(json["temperature"], json!(0.2_f32));
        assert_eq!(json["top_p"], json!(0.9_f32));
        assert_eq!(json["stop"], json!(["STOP"]));
        // `max_tokens`, not `max_completion_tokens`: the field generic
        // servers accept.
        assert_eq!(json["max_tokens"], json!(256));
        assert_eq!(json["tools"][0]["type"], "function");
        assert_eq!(json["tools"][0]["function"]["name"], "list_dir");
        assert_eq!(json["tools"][0]["function"]["parameters"]["type"], "object");

        let messages = json["messages"].as_array().expect("messages array");
        assert_eq!(messages.len(), 5);
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[0]["content"], "be terse");
        assert_eq!(messages[1]["role"], "user");
        assert_eq!(messages[1]["content"], "list files");
        assert_eq!(messages[2]["role"], "assistant");
        assert_eq!(messages[2]["content"], "checking");
        assert_eq!(
            messages[2]["tool_calls"][0],
            json!({
                "id": "call_0",
                "type": "function",
                "function": { "name": "list_dir", "arguments": "{\"path\":\".\"}" }
            })
        );
        assert_eq!(messages[3]["role"], "tool");
        assert_eq!(messages[3]["tool_call_id"], "call_0");
        assert_eq!(messages[3]["content"], "[\"src\"]");
        assert_eq!(messages[4]["role"], "user");
        assert_eq!(messages[4]["content"], "thanks");
    }

    #[test]
    fn system_messages_fold_into_one_leading_wire_message() {
        let req = ModelRequest {
            system: Some("a".into()),
            messages: vec![
                Message::text(Role::System, "b"),
                Message::text(Role::User, "hi"),
            ],
            tools: vec![],
            params: ChatParams::new("gpt-4o-mini"),
        }
        .normalized();

        let json =
            serde_json::to_value(request_body(&req, &OPENAI_COMPATIBLE)).expect("body serializes");
        let messages = json["messages"].as_array().expect("messages");
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["role"], "system");
        assert_eq!(messages[0]["content"], "a\n\nb");
        assert_eq!(messages[1]["role"], "user");
        assert!(json.get("tools").is_none());
        assert!(json.get("temperature").is_none());
        assert!(json.get("max_tokens").is_none());
    }

    #[test]
    fn an_assistant_turn_with_no_text_omits_content() {
        let req = ModelRequest {
            system: None,
            messages: vec![Message {
                annotations: Default::default(),
                role: Role::Assistant,
                content: vec![Content::ToolCall(ToolCall {
                    id: "call_0".into(),
                    name: "odd".into(),
                    args: Value::Null,
                    provider_data: Value::Null,
                })],
            }],
            tools: vec![],
            params: ChatParams::new("gpt-4o-mini"),
        };

        let json =
            serde_json::to_value(request_body(&req, &OPENAI_COMPATIBLE)).expect("body serializes");
        let messages = json["messages"].as_array().expect("messages");
        assert_eq!(messages.len(), 1);
        assert!(messages[0].get("content").is_none());
        assert_eq!(messages[0]["tool_calls"][0]["function"]["arguments"], "{}");
    }

    #[test]
    fn an_empty_assistant_turn_is_dropped_and_user_tool_results_keep_their_role() {
        let req = ModelRequest {
            system: None,
            messages: vec![
                Message {
                    annotations: Default::default(),
                    role: Role::Assistant,
                    content: vec![],
                },
                Message {
                    annotations: Default::default(),
                    role: Role::User,
                    content: vec![
                        Content::Text("and then".into()),
                        Content::ToolResult(ToolResult::failure("call_9", "boom")),
                    ],
                },
            ],
            tools: vec![],
            params: ChatParams::new("gpt-4o-mini"),
        };

        let json =
            serde_json::to_value(request_body(&req, &OPENAI_COMPATIBLE)).expect("body serializes");
        let messages = json["messages"].as_array().expect("messages");
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["role"], "user");
        assert_eq!(messages[1]["role"], "tool");
        assert_eq!(messages[1]["tool_call_id"], "call_9");
        assert_eq!(messages[1]["content"], "boom");
    }

    #[test]
    fn a_user_turn_with_images_maps_to_content_parts() {
        let req = ModelRequest {
            system: None,
            messages: vec![Message::text_with_images(
                Role::User,
                "what is this?",
                vec![Image::new(ImageMediaType::Png, "aGVsbG8=")],
            )],
            tools: vec![],
            params: ChatParams::new("gpt-4o-mini"),
        };

        let body = serde_json::to_string(&request_body(&req, &OPENAI_COMPATIBLE))
            .expect("body serializes");
        assert!(
            body.contains(concat!(
                r#""content":[{"type":"text","text":"what is this?"},"#,
                r#"{"type":"image_url","#,
                r#""image_url":{"url":"data:image/png;base64,aGVsbG8="}}]"#,
            ),),
            "{body}"
        );
        // The array replaces the bare string outright: no text leaks
        // outside the parts.
        assert!(!body.contains(r#""content":""#), "{body}");
    }

    #[test]
    fn parts_keep_the_message_block_order() {
        let req = ModelRequest {
            system: None,
            messages: vec![Message {
                annotations: Default::default(),
                role: Role::User,
                content: vec![
                    Content::Text("first".into()),
                    Content::Image(Image::new(ImageMediaType::Png, "cG5n")),
                    Content::Text("second".into()),
                ],
            }],
            tools: vec![],
            params: ChatParams::new("gpt-4o-mini"),
        };

        let body = serde_json::to_string(&request_body(&req, &OPENAI_COMPATIBLE))
            .expect("body serializes");
        assert!(
            body.contains(concat!(
                r#""content":[{"type":"text","text":"first"},"#,
                r#"{"type":"image_url","#,
                r#""image_url":{"url":"data:image/png;base64,cG5n"}},"#,
                r#"{"type":"text","text":"second"}]"#,
            ),),
            "{body}"
        );
    }

    #[test]
    fn two_images_of_different_media_types_become_two_image_parts() {
        let req = ModelRequest {
            system: None,
            messages: vec![Message::text_with_images(
                Role::User,
                "compare",
                vec![
                    Image::new(ImageMediaType::Png, "cG5n"),
                    Image::new(ImageMediaType::Webp, "d2VicA=="),
                ],
            )],
            tools: vec![],
            params: ChatParams::new("gpt-4o-mini"),
        };

        let body = serde_json::to_string(&request_body(&req, &OPENAI_COMPATIBLE))
            .expect("body serializes");
        assert_eq!(body.matches(r#""type":"image_url""#).count(), 2, "{body}");
        assert!(
            body.contains(r#"{"url":"data:image/png;base64,cG5n"}"#),
            "{body}"
        );
        assert!(
            body.contains(r#"{"url":"data:image/webp;base64,d2VicA=="}"#),
            "{body}"
        );
    }

    #[test]
    fn a_tool_results_images_ride_a_follow_up_user_turn() {
        let req = ModelRequest {
            system: None,
            messages: vec![Message {
                annotations: Default::default(),
                role: Role::Tool,
                content: vec![Content::ToolResult(
                    ToolResult::success("call_0", "out").with_images(vec![
                        Image::new(ImageMediaType::Png, "cG5n"),
                        Image::new(ImageMediaType::Jpeg, "anM="),
                    ]),
                )],
            }],
            tools: vec![],
            params: ChatParams::new("gpt-4o-mini"),
        };

        let body =
            serde_json::to_value(request_body(&req, &OPENAI_COMPATIBLE)).expect("body serializes");
        let messages = body["messages"].as_array().expect("messages array");
        // The tool message keeps its role, its call id, and its bare text;
        // the note is gone.
        assert_eq!(messages[0]["role"], "tool");
        assert_eq!(messages[0]["tool_call_id"], "call_0");
        assert_eq!(messages[0]["content"], "out");
        // The images follow in a user turn that names the call, as
        // image_url data-URI parts, the shape a pasted image rides.
        assert_eq!(messages[1]["role"], "user");
        let parts = messages[1]["content"].as_array().expect("parts array");
        assert_eq!(parts.len(), 3, "{parts:?}");
        assert_eq!(
            parts[0],
            serde_json::json!({ "type": "text", "text": "[2 image(s) returned by tool call call_0]" })
        );
        assert_eq!(
            parts[1],
            serde_json::json!({ "type": "image_url", "image_url": { "url": "data:image/png;base64,cG5n" } })
        );
        assert_eq!(
            parts[2],
            serde_json::json!({ "type": "image_url", "image_url": { "url": "data:image/jpeg;base64,anM=" } })
        );
        assert_eq!(messages.len(), 2);
    }

    #[test]
    fn results_without_images_gain_no_image_turn_and_ordering_holds() {
        let req = ModelRequest {
            system: None,
            messages: vec![Message {
                annotations: Default::default(),
                role: Role::Tool,
                content: vec![
                    Content::ToolResult(ToolResult::success("call_0", "first")),
                    Content::ToolResult(
                        ToolResult::success("call_1", "second")
                            .with_images(vec![Image::new(ImageMediaType::Png, "cG5n")]),
                    ),
                    Content::ToolResult(ToolResult::success("call_2", "third")),
                ],
            }],
            tools: vec![],
            params: ChatParams::new("gpt-4o-mini"),
        };

        let body =
            serde_json::to_value(request_body(&req, &OPENAI_COMPATIBLE)).expect("body serializes");
        let messages = body["messages"].as_array().expect("messages array");
        // Each result's tool message, then the one image turn right after
        // the result it belongs to; the bare results gain no turn.
        let roles: Vec<&str> = messages
            .iter()
            .map(|message| message["role"].as_str().expect("role"))
            .collect();
        assert_eq!(roles, ["tool", "tool", "user", "tool"], "{roles:?}");
        assert_eq!(messages[0]["tool_call_id"], "call_0");
        assert_eq!(messages[1]["tool_call_id"], "call_1");
        assert_eq!(messages[3]["tool_call_id"], "call_2");
        let parts = messages[2]["content"].as_array().expect("parts array");
        assert_eq!(
            parts[0]["text"],
            "[1 image(s) returned by tool call call_1]"
        );
        assert_eq!(parts.len(), 2);
    }

    #[test]
    fn a_text_only_turn_keeps_the_bare_content_string() {
        let req = ModelRequest {
            system: Some("be terse".into()),
            messages: vec![
                Message::text(Role::User, "list files"),
                Message {
                    annotations: Default::default(),
                    role: Role::Assistant,
                    content: vec![Content::Text("checking".into())],
                },
                Message {
                    annotations: Default::default(),
                    role: Role::Tool,
                    content: vec![Content::ToolResult(ToolResult::success("call_0", "[]"))],
                },
            ],
            tools: vec![],
            params: ChatParams::new("gpt-4o-mini"),
        };

        // Byte-identical to the pre-parts shape: every content is a JSON
        // string, on every role, and no parts machinery appears.
        let body = serde_json::to_string(&request_body(&req, &OPENAI_COMPATIBLE))
            .expect("body serializes");
        assert!(body.contains(r#""content":"be terse""#), "{body}");
        assert!(body.contains(r#""content":"list files""#), "{body}");
        assert!(body.contains(r#""content":"checking""#), "{body}");
        assert!(body.contains(r#""content":"[]""#), "{body}");
        assert!(!body.contains("image_url"), "{body}");
    }

    #[test]
    fn text_chunks_assemble_end_turn_with_usage() {
        let mut assembler = ChunkAssembler::new(&OPENAI_COMPATIBLE);
        let mut sink = Collector::new();
        assembler
            .push(
                chunk(concat!(
                    "{\"id\":\"cmpl-1\",\"choices\":[{\"index\":0,",
                    "\"delta\":{\"role\":\"assistant\",\"content\":\"Hel\"},",
                    "\"finish_reason\":null}]}"
                )),
                &mut sink,
            )
            .expect("chunk feeds");
        assembler
            .push(
                chunk(
                    "{\"choices\":[{\"delta\":{\"content\":\"lo\"},\"finish_reason\":\"stop\"}]}",
                ),
                &mut sink,
            )
            .expect("chunk feeds");
        // The usage-only final chunk: no choices at all.
        assembler
            .push(
                chunk(concat!(
                    "{\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2,",
                    "\"total_tokens\":12,\"prompt_tokens_details\":{\"cached_tokens\":4}}}"
                )),
                &mut sink,
            )
            .expect("chunk feeds");
        let out = assembler.finish();

        assert_eq!(
            out.message,
            Message {
                annotations: Default::default(),
                role: Role::Assistant,
                content: vec![Content::Text("Hello".into())],
            }
        );
        assert_eq!(out.stop_reason, StopReason::EndTurn);
        assert_eq!(
            out.usage,
            Usage {
                cost_usd: None,
                input_tokens: 10,
                output_tokens: 2,
                cached_input_tokens: 4,
            }
        );
        // The usage-only final chunk follows the text: the tally fires
        // once, right before `StepEnd`.
        assert_eq!(
            sink.0,
            vec![
                "TextDelta(\"Hel\")",
                "TextDelta(\"lo\")",
                "Usage(Usage { input_tokens: 10, output_tokens: 2, cached_input_tokens: 4 })",
            ]
        );
    }

    #[test]
    fn copilot_usage_sets_the_authoritative_cost() {
        let mut assembler = ChunkAssembler::new(&OPENAI_COMPATIBLE);
        let mut sink = Collector::new();
        assembler
            .push(
                chunk(concat!(
                    r#"{"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":2},"#,
                    r#""copilot_usage":{"total_nano_aiu":1500000000}}"#
                )),
                &mut sink,
            )
            .expect("chunk feeds");
        let out = assembler.finish();

        assert_eq!(out.usage.input_tokens, 10);
        let cost = out.usage.cost_usd.expect("the proxy's bill is kept");
        assert!(
            (cost - 0.015).abs() < 1e-12,
            "1.5e9 nano-AIU is $0.015: {cost}"
        );
    }

    #[test]
    fn a_zero_copilot_bill_is_authoritative_not_absent() {
        let mut assembler = ChunkAssembler::new(&OPENAI_COMPATIBLE);
        let mut sink = Collector::new();
        assembler
            .push(
                chunk(r#"{"choices":[],"copilot_usage":{"total_nano_aiu":0}}"#),
                &mut sink,
            )
            .expect("chunk feeds");
        let out = assembler.finish();
        assert_eq!(out.usage.cost_usd, Some(0.0));
    }

    #[test]
    fn chunk_boundaries_never_reach_the_history_wire() {
        // The regression: per-chunk text parts replayed next request as
        // `Hel\n\nlo`, and the model mimicked the shredded format.
        let mut assembler = ChunkAssembler::new(&OPENAI_COMPATIBLE);
        let mut sink = Collector::new();
        for piece in ["to", " re", " -add"] {
            assembler
                .push(
                    chunk(&format!(
                        r#"{{"choices":[{{"delta":{{"content":"{piece}"}}}}]}}"#
                    )),
                    &mut sink,
                )
                .expect("chunk feeds");
        }
        let out = assembler.finish();

        let req = ModelRequest {
            system: None,
            messages: vec![out.message, Message::text(Role::User, "go on")],
            tools: Vec::new(),
            params: ChatParams::new("gpt-4o-mini"),
        };
        let json =
            serde_json::to_value(request_body(&req, &OPENAI_COMPATIBLE)).expect("body serializes");
        let messages = json["messages"].as_array().expect("messages array");
        assert_eq!(messages[0]["role"], "assistant");
        assert_eq!(messages[0]["content"], "to re -add");
    }

    #[test]
    fn a_stream_without_a_usage_chunk_degrades_to_zero_usage() {
        // A server that ignores stream_options sends no usage at all,
        // that is a degenerate but valid stream, not an error.
        let mut assembler = ChunkAssembler::new(&OPENAI_COMPATIBLE);
        let mut sink = Collector::new();
        assembler
            .push(
                chunk(
                    "{\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}",
                ),
                &mut sink,
            )
            .expect("chunk feeds");
        let out = assembler.finish();

        assert_eq!(out.usage, Usage::default());
        assert_eq!(out.stop_reason, StopReason::EndTurn);
    }

    #[test]
    fn tool_call_fragments_assemble_tool_use() {
        let mut assembler = ChunkAssembler::new(&OPENAI_COMPATIBLE);
        let mut sink = Collector::new();
        // First fragment: id + name; later fragments: argument text pieces.
        assembler
            .push(
                chunk(concat!(
                    "{\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,",
                    "\"id\":\"call_abc\",\"type\":\"function\",",
                    "\"function\":{\"name\":\"echo\",\"arguments\":\"\"}}]}}]}"
                )),
                &mut sink,
            )
            .expect("chunk feeds");
        assembler
            .push(
                chunk(concat!(
                    "{\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,",
                    "\"function\":{\"arguments\":\"{\\\"x\\\":\"}}]}}]}"
                )),
                &mut sink,
            )
            .expect("chunk feeds");
        assembler
            .push(
                chunk(concat!(
                    "{\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,",
                    "\"function\":{\"arguments\":\"1}\"}}]},\"finish_reason\":\"tool_calls\"}]}"
                )),
                &mut sink,
            )
            .expect("chunk feeds");
        let out = assembler.finish();

        assert_eq!(out.stop_reason, StopReason::ToolUse);
        assert_eq!(
            out.message.content,
            vec![Content::ToolCall(ToolCall {
                id: "call_abc".into(),
                name: "echo".into(),
                args: json!({ "x": 1 }),
                provider_data: Value::Null,
            })]
        );
        assert_eq!(
            sink.0,
            vec![
                "ToolCallStart { id: \"call_abc\", name: \"echo\" }".to_owned(),
                "ToolCallArgsDelta { id: \"call_abc\", delta: \"{\\\"x\\\":\" }".to_owned(),
                "ToolCallArgsDelta { id: \"call_abc\", delta: \"1}\" }".to_owned(),
            ]
        );
    }

    #[test]
    fn parallel_calls_keep_their_index_order_and_first_seen_ids() {
        let mut assembler = ChunkAssembler::new(&OPENAI_COMPATIBLE);
        let mut sink = Collector::new();
        assembler
            .push(
                chunk(concat!(
                    "{\"choices\":[{\"delta\":{\"tool_calls\":[",
                    "{\"index\":1,\"id\":\"call_b\",\"type\":\"function\",",
                    "\"function\":{\"name\":\"b\",\"arguments\":\"{}\"}},",
                    "{\"index\":0,\"id\":\"call_a\",\"type\":\"function\",",
                    "\"function\":{\"name\":\"a\",\"arguments\":\"{}\"}}]}}]}"
                )),
                &mut sink,
            )
            .expect("chunk feeds");
        let out = assembler.finish();

        let ids: Vec<String> = out
            .message
            .content
            .iter()
            .filter_map(|content| match content {
                Content::ToolCall(call) => Some(call.id.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(ids, vec!["call_a".to_owned(), "call_b".to_owned()]);
    }

    #[test]
    fn an_idless_first_fragment_gets_a_synthesized_id_and_bad_args_are_wrapped() {
        let mut assembler = ChunkAssembler::new(&OPENAI_COMPATIBLE);
        let mut sink = Collector::new();
        assembler
            .push(
                chunk(concat!(
                    "{\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":2,",
                    "\"function\":{\"name\":\"odd\",\"arguments\":\"not json\"}}]},",
                    "\"finish_reason\":\"tool_calls\"}]}"
                )),
                &mut sink,
            )
            .expect("chunk feeds");
        let out = assembler.finish();

        assert_eq!(
            out.message.content,
            vec![Content::ToolCall(ToolCall {
                id: "call_2".into(),
                name: "odd".into(),
                args: json!({ "_openai_args_text": "not json" }),
                provider_data: Value::Null,
            })]
        );
        assert_eq!(out.stop_reason, StopReason::ToolUse);
    }

    #[test]
    fn a_nameless_call_fragment_is_dropped_for_text() {
        // A malformed stream can carry a fragment with no name element
        // at all: the text survives, and the half-call never rides the
        // transcript nor forces a tool-use verdict the message cannot
        // back.
        let mut assembler = ChunkAssembler::new(&OPENAI_COMPATIBLE);
        let mut sink = Collector::new();
        assembler
            .push(
                chunk(concat!(
                    "{\"choices\":[{\"delta\":{\"content\":\"half-way\",",
                    "\"tool_calls\":[{\"index\":0,\"id\":\"call_abc\",",
                    "\"type\":\"function\",",
                    "\"function\":{\"arguments\":\"{\\\"x\\\":1}\"}}]},",
                    "\"finish_reason\":\"stop\"}]}"
                )),
                &mut sink,
            )
            .expect("chunk feeds");
        let out = assembler.finish();

        assert_eq!(out.message.content, vec![Content::Text("half-way".into())]);
        assert_eq!(out.stop_reason, StopReason::EndTurn);
    }

    #[test]
    fn empty_arguments_become_an_empty_object() {
        let mut assembler = ChunkAssembler::new(&OPENAI_COMPATIBLE);
        let mut sink = Collector::new();
        assembler
            .push(
                chunk(concat!(
                    "{\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,",
                    "\"id\":\"call_0\",\"type\":\"function\",\"function\":{\"name\":\"bare\"}}]},",
                    "\"finish_reason\":\"tool_calls\"}]}"
                )),
                &mut sink,
            )
            .expect("chunk feeds");
        let out = assembler.finish();

        assert_eq!(
            out.message.content,
            vec![Content::ToolCall(ToolCall {
                id: "call_0".into(),
                name: "bare".into(),
                args: json!({}),
                provider_data: Value::Null,
            })]
        );
    }

    #[test]
    fn a_tool_call_beats_the_wire_finish_reason() {
        // Compatible servers disagree on the reason for tool-call turns.
        let mut assembler = ChunkAssembler::new(&OPENAI_COMPATIBLE);
        let mut sink = Collector::new();
        assembler
            .push(
                chunk(concat!(
                    "{\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,",
                    "\"id\":\"call_0\",\"type\":\"function\",",
                    "\"function\":{\"name\":\"a\",\"arguments\":\"{}\"}}]},",
                    "\"finish_reason\":\"stop\"}]}"
                )),
                &mut sink,
            )
            .expect("chunk feeds");
        assert_eq!(assembler.finish().stop_reason, StopReason::ToolUse);
    }

    #[test]
    fn finish_reasons_map_onto_stop_reasons() {
        let cases: &[(&str, StopReason)] = &[
            ("stop", StopReason::EndTurn),
            ("length", StopReason::MaxTokens),
            ("tool_calls", StopReason::ToolUse),
            // The legacy pre-tool_calls reason.
            ("function", StopReason::ToolUse),
            ("content_filter", StopReason::Other("content_filter".into())),
            ("server_error", StopReason::Other("server_error".into())),
        ];
        for (reason, expected) in cases {
            let mut assembler = ChunkAssembler::new(&OPENAI_COMPATIBLE);
            let mut sink = Collector::new();
            assembler
                .push(
                    chunk(&format!(
                        "{{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"{reason}\"}}]}}"
                    )),
                    &mut sink,
                )
                .expect("chunk feeds");
            assert_eq!(assembler.finish().stop_reason, *expected, "for {reason}");
        }

        // No finish reason at all defaults to EndTurn.
        let mut assembler = ChunkAssembler::new(&OPENAI_COMPATIBLE);
        let mut sink = Collector::new();
        assembler
            .push(
                chunk("{\"choices\":[{\"delta\":{\"content\":\"x\"}}]}"),
                &mut sink,
            )
            .expect("chunk feeds");
        assert_eq!(assembler.finish().stop_reason, StopReason::EndTurn);
    }

    #[test]
    fn deepseeks_top_level_cache_split_maps_to_cached_tokens() {
        let mut assembler = ChunkAssembler::new(&OPENAI_COMPATIBLE);
        let mut sink = Collector::new();
        assembler
            .push(
                chunk(concat!(
                    "{\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":2,",
                    "\"prompt_cache_hit_tokens\":80,\"prompt_cache_miss_tokens\":20}}"
                )),
                &mut sink,
            )
            .expect("chunk feeds");
        let out = assembler.finish();

        // DeepSeek names the KV-cache split at the top level; the cached
        // subset is the hit side, still inside prompt_tokens.
        assert_eq!(out.usage.input_tokens, 100);
        assert_eq!(out.usage.cached_input_tokens, 80);
    }

    #[test]
    fn the_generic_dialect_never_names_a_cache_directive() {
        // OpenAI shapes cache implicitly; even an id whose vendor caches
        // by opt-in elsewhere (OpenRouter's Anthropic routes) leaves
        // bare, the directive is OpenRouter's spelling and has no
        // generic meaning.
        let req = ModelRequest {
            system: None,
            messages: vec![Message::text(Role::User, "hello")],
            tools: Vec::new(),
            params: ChatParams {
                model: "anthropic/claude-opus-5.5".into(),
                ..ChatParams::new("anthropic/claude-opus-5.5")
            },
        };
        let body =
            serde_json::to_value(request_body(&req, &OPENAI_COMPATIBLE)).expect("body serializes");
        assert!(body.get("cache_control").is_none(), "{body}");

        // The conversation key has no generic meaning either: even a
        // request carrying one stays off the wire, the strict servers
        // behind this dialect reject unknown top-level fields.
        let mut req = req;
        req.params.session_id = Some("20261120120000-00".into());
        let body =
            serde_json::to_value(request_body(&req, &OPENAI_COMPATIBLE)).expect("body serializes");
        assert!(body.get("session_id").is_none(), "{body}");
    }

    #[test]
    fn a_named_thinking_effort_rides_in_reasoning_effort() {
        let mut req = ModelRequest {
            system: None,
            messages: vec![Message::text(Role::User, "hello")],
            tools: Vec::new(),
            params: ChatParams {
                model: "gpt-4o-mini".into(),
                temperature: None,
                top_p: None,
                max_tokens: None,
                stop: Vec::new(),
                thinking: ThinkingEffort::High,
                session_id: None,
            },
        };
        let body = serde_json::to_string(&request_body(&req, &OPENAI_COMPATIBLE)).unwrap();
        assert!(body.contains("\"reasoning_effort\":\"high\""), "{body}");

        // Default sends nothing: strict endpoints keep their shape.
        req.params.thinking = ThinkingEffort::Default;
        let body = serde_json::to_string(&request_body(&req, &OPENAI_COMPATIBLE)).unwrap();
        assert!(!body.contains("reasoning_effort"), "{body}");
    }

    #[test]
    fn mistral_content_chunks_stream_text_and_thinking_in_order() {
        let mut assembler = ChunkAssembler::new(&OPENAI_COMPATIBLE);
        let mut sink = Collector::new();
        // Mistral's list arm mixes a thinking chunk with visible text,
        // then switches back to the bare string arm mid-stream.
        assembler
            .push(
                chunk(concat!(
                    "{\"choices\":[{\"delta\":{\"content\":[",
                    "{\"type\":\"thinking\",\"thinking\":[",
                    "{\"type\":\"text\",\"text\":\"plan\"}]},",
                    "{\"type\":\"text\",\"text\":\"Hel\"}]},",
                    "\"finish_reason\":null}]}"
                )),
                &mut sink,
            )
            .expect("chunk feeds");
        assembler
            .push(
                chunk(
                    "{\"choices\":[{\"delta\":{\"content\":\"lo\"},\"finish_reason\":\"stop\"}]}",
                ),
                &mut sink,
            )
            .expect("chunk feeds");
        let out = assembler.finish();

        assert_eq!(out.message.content, vec![Content::Text("Hello".into())]);
        assert_eq!(
            sink.0,
            vec![
                "ThinkingDelta(\"plan\")".to_owned(),
                "TextDelta(\"Hel\")".to_owned(),
                "TextDelta(\"lo\")".to_owned(),
            ]
        );
    }

    #[test]
    fn mistral_thinking_before_a_tool_call_is_kept_for_replay() {
        let mut assembler = ChunkAssembler::new(&OPENAI_COMPATIBLE);
        let mut sink = Collector::new();
        assembler
            .push(
                chunk(concat!(
                    "{\"choices\":[{\"delta\":{\"content\":[",
                    "{\"type\":\"thinking\",\"thinking\":[",
                    "{\"type\":\"text\",\"text\":\"plan\"}]}],",
                    "\"tool_calls\":[{\"index\":0,\"id\":\"call_0\",",
                    "\"function\":{\"name\":\"echo\",\"arguments\":\"{}\"}}]},",
                    "\"finish_reason\":\"tool_calls\"}]}"
                )),
                &mut sink,
            )
            .expect("chunk feeds");
        let out = assembler.finish();

        assert_eq!(
            out.message.content,
            vec![Content::ToolCall(ToolCall {
                id: "call_0".into(),
                name: "echo".into(),
                args: json!({}),
                provider_data: json!({ "reasoning": "plan" }),
            })]
        );
    }

    #[test]
    fn mistral_object_arguments_and_null_ids_still_assemble() {
        let mut assembler = ChunkAssembler::new(&OPENAI_COMPATIBLE);
        let mut sink = Collector::new();
        assembler
            .push(
                chunk(concat!(
                    "{\"choices\":[{\"delta\":{\"tool_calls\":[",
                    "{\"index\":0,\"id\":\"null\",\"function\":{",
                    "\"name\":\"echo\",\"arguments\":{\"x\":1}}}]},",
                    "\"finish_reason\":\"tool_calls\"}]}"
                )),
                &mut sink,
            )
            .expect("chunk feeds");
        let out = assembler.finish();

        assert_eq!(
            out.message.content,
            vec![Content::ToolCall(ToolCall {
                id: "call_0".into(),
                name: "echo".into(),
                args: json!({ "x": 1 }),
                provider_data: Value::Null,
            })]
        );
        assert_eq!(out.stop_reason, StopReason::ToolUse);
    }

    #[test]
    fn reasoning_content_streams_but_never_reaches_the_message() {
        let mut assembler = ChunkAssembler::new(&OPENAI_COMPATIBLE);
        let mut sink = Collector::new();
        // Both fields empty: nothing emits.
        assembler
            .push(
                chunk("{\"choices\":[{\"delta\":{\"content\":\"\",\"reasoning_content\":\"\"}}]}"),
                &mut sink,
            )
            .expect("chunk feeds");
        // A reasoning piece emits its own delta...
        assembler
            .push(
                chunk("{\"choices\":[{\"delta\":{\"reasoning_content\":\"hmm\"}}]}"),
                &mut sink,
            )
            .expect("chunk feeds");
        // ...and the reply text follows untouched by it.
        assembler
            .push(
                chunk(
                    "{\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}",
                ),
                &mut sink,
            )
            .expect("chunk feeds");
        let out = assembler.finish();

        assert_eq!(out.message.content, vec![Content::Text("ok".into())]);
        assert_eq!(
            sink.0,
            vec![
                "ThinkingDelta(\"hmm\")".to_owned(),
                "TextDelta(\"ok\")".to_owned()
            ]
        );
    }

    #[test]
    fn assistant_reasoning_replays_from_provider_data() {
        let reasoning = "I should list the files first";
        let req = ModelRequest {
            system: None,
            messages: vec![Message {
                annotations: Default::default(),
                role: Role::Assistant,
                content: vec![Content::ToolCall(ToolCall {
                    id: "call_0".into(),
                    name: "a".into(),
                    args: json!({}),
                    provider_data: json!({ "reasoning": reasoning }),
                })],
            }],
            tools: Vec::new(),
            params: ChatParams {
                model: "gpt-4o-mini".into(),
                temperature: None,
                top_p: None,
                max_tokens: None,
                stop: Vec::new(),
                thinking: ThinkingEffort::Default,
                session_id: None,
            },
        };
        let body = request_body(&req, &OPENAI_COMPATIBLE);
        let assistant = &body.messages[0];
        assert_eq!(assistant.role, "assistant");
        assert_eq!(assistant.reasoning_content.as_deref(), Some(reasoning));

        // Without stored reasoning the field stays absent.
        let plain = ModelRequest {
            system: None,
            messages: vec![Message::text(Role::User, "hello")],
            tools: Vec::new(),
            params: req.params.clone(),
        };
        let body = request_body(&plain, &OPENAI_COMPATIBLE);
        assert!(
            body.messages
                .iter()
                .all(|m| m.reasoning_content.is_none() && m.reasoning.is_none()),
            "{body:?}"
        );
    }

    #[test]
    fn reasoning_content_before_a_tool_call_is_kept_for_replay() {
        let mut assembler = ChunkAssembler::new(&OPENAI_COMPATIBLE);
        let mut sink = Collector::new();
        for payload in [
            r#"{"choices":[{"delta":{"reasoning_content":"I should list "}}]}"#,
            r#"{"choices":[{"delta":{"reasoning_content":"the files first"}}]}"#,
            concat!(
                r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"#,
                r#""id":"call_0","type":"function","#,
                r#""function":{"name":"a","arguments":"{}"}}]}}]}"#
            ),
        ] {
            assembler
                .push(chunk(payload), &mut sink)
                .expect("chunk feeds");
        }
        let out = assembler.finish();

        // The reasoning rides in the call's provider data for replay; it
        // never joins the message text.
        assert_eq!(
            out.message.content,
            vec![Content::ToolCall(ToolCall {
                id: "call_0".into(),
                name: "a".into(),
                args: json!({}),
                provider_data: json!({ "reasoning": "I should list the files first" }),
            })]
        );
    }

    #[test]
    fn last_finish_reason_and_usage_win() {
        let mut assembler = ChunkAssembler::new(&OPENAI_COMPATIBLE);
        let mut sink = Collector::new();
        assembler
            .push(
                chunk(concat!(
                    "{\"choices\":[{\"delta\":{\"content\":\"x\"},\"finish_reason\":\"stop\"}],",
                    "\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":0}}"
                )),
                &mut sink,
            )
            .expect("chunk feeds");
        assembler
            .push(
                chunk(concat!(
                    "{\"choices\":[],\"usage\":{\"prompt_tokens\":9,\"completion_tokens\":7,",
                    "\"prompt_tokens_details\":{\"cached_tokens\":3}}}"
                )),
                &mut sink,
            )
            .expect("chunk feeds");
        let out = assembler.finish();

        assert_eq!(out.stop_reason, StopReason::EndTurn);
        assert_eq!(
            out.usage,
            Usage {
                cost_usd: None,
                input_tokens: 9,
                output_tokens: 7,
                cached_input_tokens: 3,
            }
        );
    }

    #[test]
    fn a_mid_stream_error_chunk_fails_the_push() {
        let mut assembler = ChunkAssembler::new(&OPENAI_COMPATIBLE);
        let mut sink = Collector::new();
        let err = assembler
            .push(
                chunk(concat!(
                    "{\"error\":{\"code\":500,\"message\":\"inference failed\",",
                    "\"type\":\"server_error\"}}"
                )),
                &mut sink,
            )
            .expect_err("mid-stream error is an error");
        assert_eq!(
            err,
            ProviderError::Api {
                message: "inference failed".into(),
                status: None,
            }
        );
        assert!(sink.0.is_empty());

        // An unshaped error body falls back to the fixed raw text.
        let mut assembler = ChunkAssembler::new(&OPENAI_COMPATIBLE);
        let mut sink = Collector::new();
        let err = assembler
            .push(chunk("{\"error\":{}}"), &mut sink)
            .expect_err("unshaped error is still an error");
        assert_eq!(
            err,
            ProviderError::Api {
                message: "mid-stream error".into(),
                status: None,
            }
        );
    }

    #[test]
    fn error_bodies_expose_the_documented_message() {
        let body: WireErrorBody = serde_json::from_str(
            "{\"error\":{\"code\":400,\"message\":\"invalid request\",\"type\":\"invalid_request_error\"}}",
        )
        .expect("error body parses");
        assert_eq!(body.message("raw"), "invalid request");

        let unshaped: WireErrorBody = serde_json::from_str("not even json").unwrap_or_default();
        assert_eq!(unshaped.message("not even json"), "not even json");
    }

    #[test]
    fn models_page_normalizes_sparse_rows() {
        let page: Value = serde_json::from_str(
            r#"{
                "object": "list",
                "data": [
                    { "id": "gpt-4o-mini", "object": "model", "owned_by": "openai" },
                    {
                        "id": "local-model",
                        "name": "Local",
                        "description": "a vLLM entry",
                        "context_length": 32768
                    },
                    { "object": "model" }
                ]
            }"#,
        )
        .expect("models page parses");
        let models = normalize_models(&page);

        // The id-less entry is dropped; the sparse one is defaulted.
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "gpt-4o-mini");
        assert_eq!(models[0].display_name, "");
        assert_eq!(models[0].input_token_limit, None);
        assert_eq!(models[0].output_token_limit, None);
        assert!(models[0].supports_chat);
        assert_eq!(models[0].pricing, None);
        assert_eq!(models[1].id, "local-model");
        assert_eq!(models[1].display_name, "Local");
        assert_eq!(models[1].input_token_limit, Some(32_768));
    }

    #[test]
    fn non_text_modalities_are_excluded_by_id() {
        let text = |id: &str| {
            is_text(&ModelCard {
                id: id.to_owned(),
                display_name: String::new(),
                description: String::new(),
                input_token_limit: None,
                output_token_limit: None,
                supports_vision: None,
                supports_chat: true,
                pricing: None,
                family: None,
                release_date: None,
                reasoning_levels: Vec::new(),
            })
        };
        // Generic servers load embedding, reranking, and speech models
        // behind the same listing as the chat models.
        assert!(!text("text-embedding-3-large"));
        assert!(!text("bge-reranker-v2-m3"));
        assert!(!text("Systran/faster-whisper-large-v3"));
        assert!(text("gpt-4o-mini"));
        assert!(text("qwen2.5-coder-7b-instruct"));
    }

    #[test]
    fn a_page_without_a_data_array_yields_no_models() {
        let models = normalize_models(&serde_json::json!({ "error": "nope" }));
        assert!(models.is_empty());
    }

    #[test]
    fn the_balance_reads_the_first_currency_entry() {
        let balance: WireBalance = serde_json::from_str(
            r#"{
                "is_available": true,
                "balance_infos": [
                    { "currency": "USD", "total_balance": "110.50", "granted_balance": "5.00" }
                ]
            }"#,
        )
        .expect("balance parses");
        assert_eq!(
            allowance(&balance),
            Some(Allowance {
                amount: "$110.50".to_owned(),
                kind: String::new(),
            })
        );

        // Another currency keeps its code beside the figure.
        let cny: WireBalance =
            serde_json::from_str(r#"{"balance_infos":[{"currency":"CNY","total_balance":"8"}]}"#)
                .expect("parses");
        assert_eq!(allowance(&cny).unwrap().amount, "¥8.00".to_owned());

        // No entries, or an unparseable figure: no allowance.
        let empty: WireBalance = serde_json::from_str(r#"{"balance_infos":[]}"#).expect("parses");
        assert_eq!(allowance(&empty), None);
    }
}

#[cfg(test)]
mod fragment_tests {
    use super::*;
    use rhema_core::event::Event;

    struct Silent;

    impl EventSink for Silent {
        fn emit(&mut self, _event: Event<'_>) {}
    }

    fn feed(assembler: &mut ChunkAssembler, json: &str) {
        let chunk: ChatCompletionChunk = serde_json::from_str(json).expect("fixture parses");
        assembler.push(chunk, &mut Silent).expect("chunk feeds");
    }

    /// Two calls in one message, each fragment naming its id and no
    /// index: a defaulted index would fold both into the first call and
    /// concatenate two JSON objects into one unparseable argument
    /// string.
    #[test]
    fn parallel_calls_without_an_index_stay_apart() {
        let mut assembler = ChunkAssembler::new(&OPENAI_COMPATIBLE);
        for json in [
            r#"{"choices":[{"delta":{"tool_calls":[{"id":"c1","function":{"name":"read","arguments":"{\"path\":"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"id":"c1","function":{"arguments":"\"a.txt\"}"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"id":"c2","function":{"name":"read","arguments":"{\"path\":"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"id":"c2","function":{"arguments":"\"b.txt\"}"}}]}}]}"#,
        ] {
            feed(&mut assembler, json);
        }
        let out = assembler.finish();

        let calls: Vec<&ToolCall> = out
            .message
            .content
            .iter()
            .filter_map(|content| match content {
                Content::ToolCall(call) => Some(call),
                _ => None,
            })
            .collect();
        assert_eq!(calls.len(), 2, "{:?}", out.message.content);
        assert_eq!(calls[0].args, serde_json::json!({ "path": "a.txt" }));
        assert_eq!(calls[1].args, serde_json::json!({ "path": "b.txt" }));
    }

    /// A server that splits its tally across chunks reports both halves:
    /// the last chunk's missing field must not zero the first chunk's.
    #[test]
    fn a_split_usage_tally_merges() {
        let mut assembler = ChunkAssembler::new(&OPENAI_COMPATIBLE);
        feed(
            &mut assembler,
            r#"{"choices":[],"usage":{"prompt_tokens":10,"prompt_tokens_details":{"cached_tokens":4}}}"#,
        );
        feed(
            &mut assembler,
            r#"{"choices":[{"delta":{"content":"hi"},"finish_reason":"stop"}],"usage":{"completion_tokens":2}}"#,
        );

        let out = assembler.finish();
        assert_eq!(
            out.usage,
            Usage {
                cost_usd: None,
                input_tokens: 10,
                output_tokens: 2,
                cached_input_tokens: 4,
            }
        );
    }
}
