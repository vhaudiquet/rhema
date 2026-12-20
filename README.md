<div align="center">
<b>ῥῆμα, "the spoken word": words that do things.</b>
</div>

<br>

<div align="center">
<img src=".github/img/a1-breath-dark.png" width="100">

<br>

<a href="https://rhema.rs">rhema.rs</a>
</div>

<br>

<h1 align="center">Rhema</h1>

<br>

Rhema is a small, embeddable agent framework in Rust.

It consists of multiple components, going from `rhema-code`, a terminal-based coding agent frontend, down to `rhema-core`, a simple library allowing step-based interactions with LLMs.

## Components

### Rhema Code (Terminal UI)

<img align="center" src=".github/img/rhema-code.png">

Get Rhema Code (Linux, macOS, and Windows):
```
curl -fsSL https://get.rhema.rs/code | sh                  # Linux, macOS, git bash
irm https://get.rhema.rs/code.ps1 | iex                    # Windows PowerShell
```

On Windows, the agent's shell commands run through Git Bash. Install
[Git for Windows](https://git-scm.com/download/win) first.

After that, `rhema update` installs the channel's newest release. The TUI
runs the same check at every start and names a newer release under its
banner; the Update page of `/settings` and `/update` install it without
leaving the terminal.

The Providers page in `/settings` shows remaining plan limits or credit
for saved logins when the provider reports them.

See <a href="./crates/rhema-code/README.md">Rhema Code README.md</a> for more.

## rhema-host-agent

The host agent is the driver assembly of the core: `ShellTools` as the
resolver, plus approval, skills, transcript, MCP, and subagents.

```rust
let mut agent = HostAgent::new(HostAgentConfig::new(
    AnthropicProvider::new(key),   // any ModelProvider
    "claude-sonnet-5-5",
    workspace,
    AllowAll,                      // or your Approval
))?;

let reply = agent
    .turn("fix the failing test", &mut Print /* your EventSink */)
    .await?;
```

## rhema-runtime-kit

The shared host-side runtime for frontends. It watches background jobs,
delivers finish notifications to the agent, provisions per-session job
and image state, and transfers images staged inside a sandbox.
`rhema-code` and `rhema-acp` use the same implementation. The kit also
owns MCP settings and the usage accounting restored with a session.

## rhema-acp

`rhema acp` serves ACP protocol v2 by default. `--protocol v1` keeps the
older one-response-per-turn contract. Both versions share the terminal's
providers, MCP settings, jobs, subagents, vision, search, decision routing,
approvals, and resume accounting.

The vendor method `_rs.rhema/mcp` lists, adds, removes, and mutes servers
in the same local store as the terminal. Job and subagent finish cards
carry `_meta` keys `rs.rhema/automatic` (boolean) and `rs.rhema/kind`
(`job` or `subagent`). Automatic Running updates carry
`rs.rhema/automatic` so clients can keep them separate from user prompts.

Model select options expose context and pricing as numbers under
`rs.rhema/context_window`, `rs.rhema/input_usd_per_mtok`, and
`rs.rhema/output_usd_per_mtok`. Vision capability is a boolean under
`rs.rhema/vision` when the model card declares it.

`session/status` also carries `_meta` key `rs.rhema/live_status`, version
1. Its `jobs` and `subagents` arrays are complete snapshots of work still
running. Each row carries its id and `ageMs`; jobs include `runKey`,
`command`, and `status`, while subagents include `name`, `phase`, and
optional context and cost figures. Empty arrays clear the client's rows.
Rhema Desktop polls this snapshot once per second when the agent
advertises `session.status`.

The snapshot is read-only and ephemeral. Asking for it does not resume a
saved session, consume a finish feed, or write driver state. Finish cards,
recovered notifications, and automatic turns keep their existing behavior.

## rhema-core

Rhema Core is the generic primitive: a provider, one `ToolResolver`, a
session, and the step boundary. `provider`, `order_tools`, and `Print`
below stand for your own implementations.

### A whole turn

```rust
let mut agent = Agent::builder()
    .provider(provider)            // any ModelProvider
    .resolver(order_tools)         // your ToolResolver: check_stock, ...
    .system("You fulfill orders.")
    .model("model-id")
    .build()?;

let mut session = Session::default();
let output = agent
    .turn("can we fulfill an order of 8 units of SKU-42?",
          &mut session, &mut Print, &ToolContext::default())
    .await?;
```

`turn` owns the loop: run the model, execute the tools it asks for, send
the results back, until it answers.

### One step

```rust
let mut session = Session::default();
session.history.push(Message::user("can we fulfill an order of 8 units of SKU-42?"));

let step = agent.step(&mut session, &mut Print, &ToolContext::default()).await?;

// The model asked for a tool; the engine ran it. The next step sends the result back.
if step.output.stop_reason == StopReason::ToolUse {
    let reply = agent.step(&mut session, &mut Print, &ToolContext::default()).await?;
}
```

`step` is the primitive: one exchange, never a loop. You own the loop,
so you can persist, cancel, or steer between rounds.

Offline demo with zero network (the mock replays a scripted exchange):

```sh
cargo run -p rhema-core --features mock --example step_demo
```
