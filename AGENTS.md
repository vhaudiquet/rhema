# AGENTS.md

Conventions for working in this tree. They apply to every commit; the
whole history follows them.

## Before every commit

Run, in order, and make sure they are clean before committing:

```sh
cargo fmt --all
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features   # keep green when touching behavior
```

The crate compiles with `#![forbid(unsafe_code)]` and
`#![deny(missing_docs)]`, so a build fails on any undocumented public
item. Do not weaken the attributes to make it pass. `cargo fmt` may
amend files you did not touch. Include those changes in the commit
(or in a separate `chore:` commit) rather than leaving the tree dirty.

## Commit messages

Follow Conventional Commits with a component scope:

```
<type>(<scope>): <short summary>
```

Rules:

- Types: `feat`, `fix`, `refactor`, `perf`, `test`, `docs`, `build`,
  `ci`, `chore`.
- Scopes match the component touched, the module name under
  `crates/rhema-core/src/`:
  - `message`: `Role`, `Content`, `Message` (`src/message.rs`)
  - `session`: the caller-owned `Session` (`src/session.rs`)
  - `request`: `ModelRequest`, `ChatParams`, `ToolSpec`
    (`src/request.rs`)
  - `output`: `ModelOutput`, `StopReason`, `Usage`, `Step`
    (`src/output.rs`)
  - `provider`: the `ModelProvider` seam (`src/provider.rs`)
  - `tool`: the `ToolResolver` seam (`src/tool.rs`)
  - `workspace`: the checkout's directory conventions: `.rhema` and
    the tiers under it (`src/workspace.rs`)
  - `event`: `Event`, `EventSink` (`src/event.rs`)
  - `engine`: the `Agent` step engine, `run_turn`, and the
    dangling-call close/revive pair (`src/engine.rs`)
  - `overlay`: the two-resolver combiner (`src/overlay.rs`)
  - `mock`: `MockProvider` (`src/mock.rs`, `mock` feature)
  - `tests`: integration suites under `crates/rhema-core/tests/`
  - `rhema-provider`: the adapter-family base: the `ModelCard` catalog
    row, the `ModelListing` catalog seam, `Pricing`, the SSE decoder,
    and the `InteractiveLogin` login-flow seam
    (`crates/rhema-provider/`)
  - `google`: the Gemini provider adapter (`crates/rhema-provider-google/`)
  - `llama-cpp`: the llama.cpp server adapter (`crates/rhema-provider-llama-cpp/`)
  - `qengine`: the QEngine adapter (`crates/rhema-provider-qengine/`)
  - `openrouter`: the OpenRouter adapter (`crates/rhema-provider-openrouter/`)
  - `anthropic`: the Anthropic Messages adapter
    (`crates/rhema-provider-anthropic/`)
  - `openai-compatible`: the generic OpenAI-compatible adapter
    (`crates/rhema-provider-openai-compatible/`)
  - `opencode`: the OpenCode Console and Go adapter
    (`crates/rhema-provider-opencode/`)
  - `copilot`: the GitHub Copilot adapter
    (`crates/rhema-provider-copilot/`)
  - `chatgpt`: the ChatGPT subscription adapter
    (`crates/rhema-provider-chatgpt/`)
  - `mistral`: the Mistral API and Mistral Vibe adapter, including the
    Vibe browser sign-in (`crates/rhema-provider-mistral/`)
  - `vercel`: the Vercel AI Gateway adapter and its Token Pass
    subscription mode, one endpoint and key for both plans
    (`crates/rhema-provider-vercel/`)
  - `fireworks`: the Fireworks.ai adapter, speaking the Responses API
    by default beside chat completions (`crates/rhema-provider-fireworks/`)
  - `provider-registry`: the fleet's name-to-adapter wiring: `build`
    turns a rhema-config `PROVIDERS` spelling plus resolved
    credentials into the turn provider and the catalog listing, one
    row per kind (`crates/rhema-provider-registry/`)
  - `model-catalog`: the live models.dev fetch, its disk cache, and
    the listing decorator the provider registry installs
    (`crates/rhema-model-catalog/`)
  - `websearch`: the web search seam: the `WebSearchProvider` trait,
    the query and result vocabulary, the fallback chain, and the
    markdown renderer (`crates/rhema-websearch/`)
  - `websearch-brave`: the Brave Search adapter
    (`crates/rhema-websearch-brave/`)
  - `websearch-exa`: the Exa adapter (`crates/rhema-websearch-exa/`)
  - `websearch-tavily`: the Tavily adapter
    (`crates/rhema-websearch-tavily/`)
  - `websearch-opencode`: the OpenCode hosted-search adapter
    (`crates/rhema-websearch-opencode/`)
  - `websearch-registry`: the fleet's name-to-adapter wiring and the
    profile-to-chain assembly (`crates/rhema-websearch-registry/`)
  - `decision`: the decision-model seam: the `DecisionProvider`
    trait, the System One request and answer vocabulary, the one
    validated call, and the text renderer (`crates/rhema-decision/`)
  - `decision-jev`: the TypeSafe Jev adapter
    (`crates/rhema-decision-jev/`)
  - `decision-clef`: the Cloudflare Clef adapter
    (`crates/rhema-decision-clef/`)
  - `decision-openrouter`: the OpenRouter Decisions adapter (the
    aggregator's route to Jev, Clef and forty-odd other System One
    models) (`crates/rhema-decision-openrouter/`)
  - `decision-opencode`: the OpenCode Console and Go Decisions
    adapter (`crates/rhema-decision-opencode/`)
  - `decision-registry`: the decision fleet's name-to-adapter wiring
    and the profile-to-provider resolution
    (`crates/rhema-decision-registry/`)
  - `mcp` is a separate workspace: the CLI client, not a rhema crate
  - `mcp-to-cli`: the schema-to-CLI mapping crate: MCP tool catalogs
    to clap commands, argv matches to JSON (its own repository,
    `git.vhaudiquet.fr/vhaudiquet/mcp-to-cli`; zero rhema deps)
  - `memory`: the agent memory layer: the `MemoryStore` contract, its
    stores, and the memory tools (`crates/rhema-memory/`)
  - `identity`: the agent accounts layer: the `IdentityStore`
    contract, its stores, and the use-never-read secret rule
    (`crates/rhema-identity/`)
  - `rsd`: resource-scoped dispatch: the dispatcher and its stores,
    plus the optional `driver` feature (sources, the handler seam, the
    lease-driven loop) (`crates/rhema-rsd/`)
  - `session-store`: the saved-session seam: the `SessionStore` trait,
    the validated id, the picker row, the error, and the replayable
    contract suite (`crates/rhema-session-store/`)
  - `session-store-file`: the reference file backend: the managed
    layout and the explicit path store
    (`crates/rhema-session-store-file/`)
  - `session-store-sqlite`: the SQLite backend
    (`crates/rhema-session-store-sqlite/`)
  - `submissions`: the requested-work lifecycle: the record and its
    statuses, the kind seam, and the built-in turn kind
    (`crates/rhema-submissions/`)
  - `forge`: the forge integration: GitHub/Gitea/GitLab clients, the
    normalized event vocabulary, the notification triage, and the RSD
    ingest path (`rhema-claw` repository, `integrations/rhema-forge-integration/`)
  - `calendar`: the calendar integration: the `Calendar` client
    contract, the ICS, CalDAV, and Google feed adapters, the
    normalized occurrence vocabulary, and the default reminder source
    (`rhema-claw` repository, `integrations/rhema-calendar-integration/`)
  - `claw`: the resident agent daemon: the first consumer of RSD's
    `driver` loop (`rhema-claw` repository)
  - `acp`: the Agent Client Protocol adapter and the `rhema acp`
    subcommand (`crates/rhema-acp/`)
  - `config`: the framework's stored section (profiles, the
    credentials rule, the persisted off switches), the directory
    conventions (`Home`), and the `Store` seam a frontend implements
    (`crates/rhema-config/`)
  - `bash`: the bash tool and the macros that ride it: the
    approval-gated shell, its executor seam, the `see`, `job`,
    `search`, and `decide` functions (`crates/rhema-bash/`)
  - `skills`: skill discovery: the markdown folders the cross-agent
    `.agents` convention and rhema's own tiers hold
    (`crates/rhema-skills/`)
  - `prompt`: the system-prompt renderer, its skills section fed by
    rhema-skills (`crates/rhema-prompt/`)
  - `sandbox`: the sandbox seam: the `Sandbox` contract, the
    `ShellSandbox` adapter, the wire protocol, the HTTP client and
    `rhema-sandboxd`, and the local sandbox (`crates/rhema-sandbox/`).
    The backends are sibling crates: local, bubblewrap (the same exec
    body behind `bwrap`'s namespaces, `crates/rhema-sandbox-bwrap/`),
    docker, lxd, ecrou, and ssh
  - `subagents`: the subagent extension: definition discovery and the
    `subagent` tool (`crates/rhema-subagents/`)
  - `transcript`: the bounded view over an unbounded session: the
    request view decorator, the slot algebra, the `zoom` tool
    (`crates/rhema-transcript/`)
  - `agent`: the host-agent driver and tools (`crates/rhema-host-agent/`)
  - `host-calls`: the authenticated host endpoint and session router for
    shell macros whose providers run on the host (`crates/rhema-host-calls/`)
  - `runtime-kit`: the job and vision monitoring and session state shared
    by frontends (`crates/rhema-runtime-kit/`)
  - `rhema-code`: the frontend crate: terminal UI and headless
    one-shot (`crates/rhema-code/`); its binary is `rhema`
  - `cloud-agent`: the cloud harness the frontends share: the
    filesystem-less assembly, the client approval gate, the per-session
    config, and the offline end-to-end. No platform dependency enters
    this crate (`crates/rhema-cloud-agent/`)
  - `cloudflare-code`: the cloud frontend: the host agent as a
    Cloudflare Durable Object, the workers-rs glue over the shared
    harness, and the sandbox daemon image
    (its own repository, `rhema-cloudflare-code`)
  - `claw-web`: the claw's Nuxt UI (`rhema-claw` repository, `web/claw/`)
  - `claw-android`: the claw's phone client: chat, status source,
    notifications (`rhema-claw` repository, `android/`)
  - `deps`: dependency additions/bumps (manifests, lockfile)
- Omit the scope entirely for repo-wide changes that do not belong to
  a single component (root config, README.md, SPEC.md).
- Summary: imperative mood ("add", never "added" or "adds"), lowercase
  first letter, no trailing period, max ~72 characters.
- Body (optional): separated by a blank line, wrapped at 72 columns;
  explain why rather than what. Reference issues as `#123`.
- A commit touching several components should be split into one commit
  per component when practical; otherwise use the dominant scope.
- **No merge commits.** Integrate work by rebasing onto the target
  branch (`git rebase`, `git pull --rebase`, `git cherry-pick`); the
  history stays linear. When several work streams run in parallel, land
  them one rebase at a time.

### Examples

```
feat(engine): resolve tool calls inside a single step
fix(engine): append an error result for a tool use with no resolver
test(engine): cover event order for scripted tool calls
feat(mock): script multi-reply providers
docs: document the step semantics and session boundary
deps: bump tokio to 1.47
chore: apply cargo fmt
```

## Code

- The crate denies missing docs (`#![deny(missing_docs)]` in
  `crates/rhema-core/src/lib.rs`): every public item carries a doc
  comment, and the module list there is the layout map. Keep it in
  sync when adding a module.
- The step engine has exactly two intended consumers (host agent,
  RSD agent); the second is a falsification test on the seams, never a
  feature. Anything that smells like dispatch, leases, or persistence
  belongs to a later crate. See SPEC.md §1 and §7 test 5.
- Comments state constraints the code cannot show; no narration.
- Anything user-facing (public API, feature flags) is reflected in
  README.md before commit.
- Design decisions that outlive the session go to `SPEC.md`, not to
  new docs or repos.
