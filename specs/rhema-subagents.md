# rhema-subagents, the subagent extension

> **Status:** v2, 2026-12-15 (decisions in §8).
> **Grounding:** SPEC.md §1 (the second-consumer discipline) and
> `specs/rhema-memory.md` (the crate-shape precedent: contract plus tools
> over `rhema-core` only).
> **One-line promise:** delegation as one tool, a subagent is a fresh
> `Agent` on a fresh `Session`, given custom instructions by the caller,
> whose final text comes back as the tool result or background job.

---

## 0. Scope

`rhema-subagents` is an **extension crate**: it sits on top of the
existing seams and changes nothing underneath. `rhema-core` is untouched;
the feature builds without it and the rest builds without it.

**In v2:**

- One generic subagent. There is one embedded `SUBAGENT.md` system prompt
  at `crates/rhema-subagents/SUBAGENT.md` and no discovery, no folder
  layouts, no frontmatter, no per-subagent names, triggers, models, or
  step budgets.
- The model sends custom instructions directly: `subagent(prompt)` starts
  a background job, `subagent(id)` fetches its report, and
  `subagent(id, prompt)` continues a stopped job. The model can also pass
  `model` to override the run's model for that call.
- `SubagentTools`: one `ToolResolver` advertising the one `subagent` tool.
  The start, fetch, and follow-up argument sets share one schema; the
  field prose states the exclusivity because the portable schema subset
  has no `oneOf`.
- A configured default subagent model, per profile: unset means the
  session's model; a set value is `<namespace>/<model>` using the same
  normalized instance-name namespace as the model picker
  (`opencode-go/deepseek-v4.1-flash`, not `opencode/...`).
- `wire`: the explicit frontend helper: attach a `SubagentTools` to a
  `HostAgentConfig`.

**OUT of v2** (each deliberately out, with the reason):

- **Custom named subagents.** A definition is only a system prompt plus
  a name; the model already knows the task and can put the role in
  `prompt`. One generic prompt avoids a discovery surface, a catalog in
  the tool schema, and a per-workspace configuration language.
- **Engine support.** No nesting in `rhema-core`, no subagent events,
  no session trees. The inner turn is driven by the tool, exactly like
  the shell drives a process.
- **Persistent subagent sessions.** A subagent's session lives for one
  job. The parent's committed tool call is the durable record; a crashed
  subagent is an error result and the parent re-delegates.
- **Per-subagent tool allowlists.** With one built-in tool (`bash`)
  there is nothing to allowlist yet.

## 1. What a subagent is here

The parent agent calls `subagent(prompt)`. The tool builds a fresh
`Agent` with the parent's stamped system prompt plus the one generic
`SUBAGENT.md` prompt appended, runs a bounded step loop over a fresh
`Session` whose first message is `prompt`, and returns the final
assistant text as the `ToolResult` by way of the background job
protocol. The parent never sees the subagent's history, only the report,
and the report lands in the parent's history like any tool result, so
commit-before-execute, revive-on-resume, and cancel-path repair keep
working unchanged.

The act of delegation is the unit of approval, not each command inside
the subagent.

## 2. Layout

```
crates/rhema-subagents/
  Cargo.toml
  SUBAGENT.md         # the one generic system prompt, embedded at build time
  src/
    lib.rs            # re-exports; #![forbid(unsafe_code)]
    prompt.rs         # the fixed prompt, job label, and step budget
    tools.rs          # SubagentTools: the `subagent` tool and the inner loop
    registry.rs       # jobs: ids, states, the cap, the subscription
    kind.rs           # child sessions, adoption, recovery
    wire.rs           # the HostAgentConfig helper
  tests/              # end-to-end over the scripted provider
```

Dependencies point outward to the existing stack: `rhema-core`,
`rhema-bash`, `rhema-prompt`, `rhema-skills`, `rhema-host-agent`, and
`rhema-config` (only for provider-kind awareness and wiring), never the
reverse.

## 3. The generic prompt

`SUBAGENT.md` is plain markdown with no frontmatter. The crate embeds it
with `include_str!` as `SYSTEM_PROMPT`. Every run carries:

- the parent's stamped prompt, computed once at wire time off the config:
  the base template rendered over the workspace, its skills (the
  disabled dropped), the environment facts, the user preferences, and
  the shell tool list the subagent actually carries;
- a blank line;
- the embedded `SUBAGENT.md` prompt verbatim.

`config.system`, the total-replacement escape hatch, replaces the stamp
whole, exactly as it replaces the parent's. A stamp that cannot render
warns and leaves the generic prompt bare, because the parent's own
construction fails on the same template.

The step budget is the crate constant `MAX_STEPS` (256). The job label
in status lines, notifications, and child descriptors is the constant
`GENERIC_NAME` (`general-purpose`).

## 4. Semantics of one `subagent` call

```
resolve(call, ctx):
  parse into Start(prompt, model?) | Fetch(id) | Send(id, prompt)
  start: ride = resolve_model(call.model ?? configured default)
  inner = ShellTools(workspace); install the parent turn's approval hook
  resolver = inner, plus a nested synchronous SubagentTools when depth allows
  agent = Agent(ride.provider, resolver, stamped(config) + SUBAGENT.md,
                params(ride.model))
  session = fresh; push user message `prompt`
  for step in 0..MAX_STEPS:
      if ctx.cancelled -> error result "cancelled"
      out = agent.step(session, sink, ctx')
      if out.stop_reason != ToolUse -> return the report
  error result "hit its step budget"
```

- **Approval is inherited, not granted.** Before the inner loop, the tool
  reads the hook installed on the parent's `ShellTools` for the current
  turn and installs it on the inner one; the hook is cleared on the way
  out. No hook installed means inner calls are rejected.
- **Where a run rides.** Precedence: the call's optional `model`
  argument, then the profile's configured default subagent model, then
  the session's provider and model. A spelling splits on its first `/`:
  the head is a namespace resolved through the frontend's factory. A
  namespace is a normalized provider instance name (the same spelling
  the model picker uses, so an instance named `OpenCode Go` is
  `opencode-go`) or a provider kind. An unresolvable namespace fails the
  call naming what is available, never a silent ride on the session's
  provider. A spelling whose head names no known namespace stays whole
  on the session's provider, so an OpenRouter-style id still works.
  A background restart re-resolves the spelling it carried, and
  continues the same child session.
- **The inner context** clones the parent's `cancelled` flag, so a user
  stop reaches the subagent's tools, and the loop checks it between
  steps. The `run_id` carries the parent's: `turn-3` becomes
  `turn-3/subagent:general-purpose`.
- **Progress rides the existing channel.** Inner text and tool output
  stay private; the inner lifecycle becomes job status (phase, context,
  spend, model), which the UI renders as one live line per job.
- **Failure is in-band.** Bad arguments, a cancelled run, a step-budget
  overrun, a provider error, or an empty report returns
  `ToolResult::failure` with the reason; the parent reacts in-band.
- **The report is capped** at the shell's output limit (50 KiB), tail
  kept.
- **Depth is bounded.** A `SubagentTools` is built with a remaining
  nesting budget (default 1: no subagent spawns another). A nested level
  gets the budget minus one, and at zero the `subagent` tool is not
  advertised.

## 5. Consumers and wiring: two inert seams, then `wire`

The feature is explicit at the frontends; the driver never discovers
subagents on its own.

1. **`rhema-core`: `Overlay`**, a two-resolver combiner, plus
   `ShellTools::current_approval`, the getter approval inheritance reads.
2. **`rhema-host-agent`: `HostAgentConfig`** carries `tools`,
   `extra_resolver`, `subagent_model`, `subagent_jobs`, and
   `subagent_providers`. `SubagentProviders` maps a namespace to a
   provider and lists the namespaces it answers for.
3. **`wire(config) -> (config, SubagentHandle)`**, and the testable
   `wire_at(&mut config) -> SubagentHandle`: build the shared shell, build
   one `SubagentTools` with the config's model, configured subagent
   model, provider factory, job cap, thinking effort, and stamped system
   prompt, then compose the resolver through `Overlay` and the steering
   through `SteeringChain`. `extra_specs(provider_namespaces)` feeds the
   same tool spec to the prompt preview.

The settings Subagents page edits two values:

- **Maximum parallel subagents** (`subagent_jobs`), 1 through 32, with
  `-`, `+`, or a digit on the cap row. The live registry moves without a
  rebuild.
- **Default subagent model** (`profile.subagent_model`), chosen from the
  shared model picker with a leading "Same as the session model" row.
  The stored spelling is `<namespace>/<model>` with the instance's
  normalized namespace. Unset means the session's model.

The frontends set `subagent_providers` from the profile: normalized
instance names resolve to that instance's backend, provider kinds fall
back to the profile's env or first-instance answer, and the list is
taught in the tool spec.

## 6. How we know it works

1. `cargo fmt --all`, `cargo clippy --workspace --all-targets
   --all-features -- -D warnings`, `cargo test --workspace
   --all-features` stay green at every commit.
2. **One call, one report**: the mock provider scripts an inner agent
   that calls `bash` then answers; the tool returns the final text, the
   inner bash ran, and the parent's history carries only the call and
   the report.
3. **Failure is in-band**: bad arguments, a scripted provider error,
   and an exhausted step budget each return an error result without
   touching the parent's turn.
4. **Approval inheritance**: with a hook installed on the parent shell,
   inner gated calls consult it; with none, they are rejected.
5. **Depth**: at the default budget the inner resolver does not offer
   `subagent`; with a budget of 2, the nested call resolves and the
   third level is where it stops.
6. **Cancellation**: a pre-set flag stops the loop before the next step.
7. **Default model**: settings store `<namespace>/<model>`; the picker
   spells an instance by its normalized name; resolution follows call
   override, configured default, session model.
8. **`wire`**: with no filesystem it attaches the one tool and the
   prompt lists it.

## 7. Explicitly not decided here

- Usage accounting in the core: a subagent's token spend never rides the
  parent's event stream. A frontend prices the registry's reported spend
  into its own session cost, and rhema-code does.
- A `--no-subagents` flag or per-workspace opt-out.
- A per-call step budget or approval policy override.

## 8. Decisions

- **Separate crate, pure extension**, `rhema-subagents` exists; nothing
  depends on it; `rhema-core` is untouched.
- **One tool, named `subagent`**, `task` read as too generic; the tool
  takes `prompt`, optional `id`, and optional `model`. It takes no
  subagent name.
- **One generic system prompt**, embedded from `SUBAGENT.md`; no
  discovery, no frontmatter, no per-subagent definitions. Callers supply
  custom instructions in `prompt`.
- **Approval: inherit the parent turn's hook**, read from the parent's
  `ShellTools` at resolve time, never a blanket `AllowAll`.
- **Explicit wiring**, frontends call `wire`; the driver stays
  subagent-agnostic.
- **Instance-based default model**, stored per profile as
  `<namespace>/<model>`, resolved through the frontend's provider
  factory like the model picker.
