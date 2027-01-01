# rhema-sandbox, the sandbox seam, its wire protocol, and the execution choice

> **Status:** implemented, 2026-10-20 (decisions in §9). The rollout in
> §7 landed; the backend set is local, Docker, LXD, ecrou, SSH, and HTTP.
> **Grounding:** SPEC.md §10-§11 (the cloud frontends; the harness
> extraction); the shim contract lives in the `rhema-cloudflare-code`
> repository's `specs/` now.
> **One-line promise:** one `Sandbox` seam any frontend can aim at any
> machine, the host, a container, a VM, a box over SSH, a cloud sandbox,
> chosen by configuration, never by which crate a frontend was born in.

---

## 0. Scope

The `Sandbox` seam already exists and is already platform-free; what is
wrong is where it lives, what it is welded to, and who cannot reach it.
This spec moves the seam into its own crate, promotes an existing wire
surface to *the* sandbox protocol, and gives `rhema-code` a choice of
where `bash` runs.

**In scope:**

- `rhema-sandbox`: the seam crate of the sandbox family: the `Sandbox`
  trait and its types, the `ShellSandbox` adapter, the wire protocol, the
  HTTP client (`HttpSandbox`), the local sandbox (`LocalSandbox` over a
  host root), the bubblewrap sandbox (`BwrapSandbox`, the local process
  body inside mount, pid, ipc, uts, and network namespaces),
  `rhema-sandboxd` (the protocol served from a host), the shared
  seeding helper, and the scripted mock.
- Deployment-selected backends in the cloud frontends: a Durable Object
  or a Vercel container may run `bash` on its platform's sandbox *or* on
  any machine speaking the protocol.
- The `rhema-code` execution choice:
  `local | bwrap | docker | lxd | ecrou | ssh`,
  stored in config, remembered per workspace, pickable in the TUI. (The
  HTTP client stays in the family for the cloud frontends; the terminal
  frontend never offered it from its picker and no longer links it.)

**Out of scope, v1:** live output streaming (SSE), the trait contract
already blesses completion-buffered delivery; the TLS/mTLS posture of
`sandboxd` on untrusted networks; VM and micro-VM *images* (that is
packaging: an image running `sandboxd` needs no new client code); a
Docker Engine API client (v1 drives the `docker` CLI); per-session
client-supplied sandbox URLs; cross-cloud session resume (a Store
problem, not a sandbox one).

## 1. The problem in this tree

This section records the tree before the extraction; it is history. The
current shape is SPEC.md §12 and the backend list in §4.

Verified against this tree. Line numbers move; the file names are the
anchor. Re-verify before implementing if the tree has moved. It has:
the rollout below landed, so the seam lives in `crates/rhema-sandbox`
and the pre-extraction homes cited below are history. The vercel
frontend shipped as item 8 and later left the tree entirely.

- **The seam is cloud-scoped.** `Sandbox`, `exec`, `seed`, `read_file`,
  `write_file`; object-safe, async, no platform dependency, lives in
  `crates/rhema-cloud-agent/src/sandbox.rs`, a crate whose lib doc opens
  "the host-agent harness the cloud frontends share". `rhema-code`
  does not depend on it and has no path to it: `run.rs` builds
  `HostAgentConfig::new`, whose default tools are `ShellTools::new`,
  the local process executor. The terminal agent can only ever run
  `bash` on the machine it was started on.
- **Frontend and sandbox are 1:1.** The Durable Object constructs
  `SandboxDo` itself (`worker/mod.rs`); the Vercel server constructs
  `VercelSandbox` itself (`server.rs`). Running the DO with `bash` on an
  EC2 box, or the Vercel container against a Cloudflare container,
  means forking a frontend.
- **The wire protocol exists but is unnamed.** The `rhema-cloudflare-code`
  repository's `deploy/cloudflare/sandbox-shim.mjs` already specifies a
  complete sandbox API,
  `exec`, `put`, `get`, `seed`, a token header, tail-capped streams,
  clamped timeouts, but its payload types are private (`ShimExec`,
  `ShimAck`, `ShimFile` in the cloudflare crate) and its only transport
  is a DO binding. It is one promotion away from being the sandbox
  protocol of the whole project.
- **Seeding is copy-pasted.** `ensure_seeded` exists twice, a DO meta
  table and a Postgres marker around the same logic: check the marker,
  git-clone the seed, write the skills.
- **The pieces below the seam are right.** `ShellExecutor`
  (`rhema-bash/src/exec.rs`) is the exec-only seam; `ShellSandbox`
  adapts `Sandbox` onto it, so the `bash` tool, spec, caps, error
  shaping, approval, is unchanged wherever commands run; subagents
  inherit the executor (`ShellTools::executor()`, used by
  `rhema-subagents`). Nothing below the seam moves in this design.

## 2. The seam: what moves, what stays

`rhema-sandbox` mirrors the provider family: the contract and shared
machinery in one crate, one adapter per backend beside it.

```
crates/rhema-sandbox/
  Cargo.toml        # features: `local` (default), `mock` (default),
                    #           `client` (reqwest), `server` (axum)
  src/
    lib.rs          # the seam: `Sandbox`, `ExecRequest`, `ExecOutcome`,
                    #   `WorkspaceSeed`, `SandboxError`, moved verbatim
    adapter.rs      # `ShellSandbox`: `Sandbox` -> `ShellExecutor`, moved
    protocol.rs     # the wire shapes and routes (§3)
    fsroot.rs       # `FsRoot`: one host dir as the sandbox fs; path
                    #   mapping and the traversal guard (§4)
    local.rs        # `LocalSandbox`: `FsRoot` + process exec (`local`)
    http.rs         # `HttpSandbox`: the protocol over HTTPS (`client`)
    server.rs       # `rhema-sandboxd`: the protocol served (`server`)
    seed.rs         # `seed_workspace`: the shared half of `ensure_seeded`
    mock.rs         # `ScriptedSandbox` (`mock`), moved
```

Dependency order stays clean:
`rhema-core ← rhema-bash ← rhema-sandbox ← {rhema-cloud-agent,
rhema-cloudflare-code, rhema-code}`. The default
build needs only serde and async-trait, wasm-clean, the same dep stance
`rhema-core` keeps; `client`, `server`, and `local` are feature-gated so
each consumer compiles only what it drives. House attributes apply:
`#![forbid(unsafe_code)]`, `#![deny(missing_docs)]`.

`rhema-cloud-agent` keeps the assembly, the gate, the config, and the
wire, and re-exports the moved names (`pub use rhema_sandbox::{...}`) so
its public surface does not churn; the re-exports go once callers import
the crate directly.

Three contract clauses move verbatim, because they are load-bearing:

- Output may arrive completion-buffered; the progress-callback shape is
  the seam a streaming transport fills in later.
- Cancellation is checked before the command starts; a command that
  completed remotely reports its true result, the model sees the truth
  whatever the turn decided meanwhile.
- The sandbox side caps streams before they cross the wire; the tool
  re-caps for display.

**The falsification test:** every backend in §4 must land with zero
trait changes. A backend that cannot express itself in
exec/seed/read/write is a trait bug, stop and fix the trait, not the
backend.

## 3. The wire protocol

The contract below is the `rhema-cloudflare-code` repository's
`deploy/cloudflare/sandbox-shim.mjs` documented surface, promoted.
`protocol.rs` owns the serde types (replacing the private `Shim*`
trio) and pins the shapes with tests, the way `wire.rs` pins the
client protocol. No version field in v1: a shape drift fails a
test here instead of a debugging session there.

- **Auth:** one shared secret in the `x-rhema-token` header on every
  route; a wrong or missing token is `401`.
- `POST /exec {command, cwd?, timeout_secs} → {exit_code, stdout,
  stderr, timed_out}`, one command, `bash -c` semantics, wall-clock
  budget. `timed_out` is the sandbox's own kill; the client maps it to
  `SandboxError::Timeout`.
- `POST /put {path, content_base64} → {error}` and
  `POST /get {path} → {content_base64 | error}`, single files, base64,
  `error: null` on success. Paths are sandbox-absolute POSIX.
- `POST /seed {git} | {tarball_base64, tarball_name?} → {error}`: the
  `WorkspaceSeed` ingress.

Caps are per-implementation policy, not protocol: the shim tail-caps
streams at 50 KiB and files at 512 KiB; `sandboxd` re-imposes equivalent
caps. What the protocol fixes is the shapes, the header, and the error
convention.

`HttpSandbox` (feature `client`) is this surface over plain HTTPS, the
same request/reply handling `SandboxDo` performs over a DO binding,
minus the binding. `rhema-sandboxd` (feature `server`) serves it from a
host: one root directory per session name under its base, exec through
the `timeout` prefix (§4), files and seeds straight on the fs, streams
capped before the reply, the token checked on every route. A DO pointed
at a `sandboxd` on any EC2 box, home server, or CI runner needs no
container binding at all, the shim, the containers-beta config, and the
wrangler plumbing become optional.

## 4. The backends

Three axes separate every choice on the list: (1) filesystem semantics,
does the runtime *share* the host fs or is its fs *disjoint*; (2) how
exec is wrapped; (3) what transport reaches it. The trait absorbs the
first, it is why the trait carries `seed`/`read_file`/`write_file` at
all, which an exec-only seam cannot express; the protocol absorbs the
third; the second is the implementation's business.

Backends fall into two families:

- **fs-sharing**, `FsRoot` plus an exec prefix: `LocalSandbox`
  (identity prefix), `rhema-sandbox-bwrap` (the local exec body behind
  `bwrap`'s argv, the workspace bound rw, the rest of the host ro or
  absent), a bind-mounted container (`docker exec` prefix).
  `read_file`/`write_file`/`seed` are plain fs under one root.
  `FsRoot` maps sandbox-absolute paths onto that root and refuses `..`
  escapes in both directions, the paths are model-influenced.
- **fs-disjoint**, every fs op crosses a boundary: copied-workspace
  containers, VMs, SSH remotes, the protocol family.

**The workspace has two postures, and the seam holds both.** A
workspace is either **copy-in**, born on the machine the frontend
runs on, so the sandbox must receive it, or **native**, born where
the executor lives, so copying is meaningless. `rhema-code` on a
laptop is the copy-in case: `local` and the mount postures make the
copy the mount itself, a copied container takes `docker cp`, and
`sandboxd` copies through the protocol's `put`/`get`. SSH is copy-in
with no mount, nothing yet answers "how does the current folder get
there", which is the mode's open piece (§8). A Durable Object serving
claw is the native case: its workspace storage IS the sandbox fs, exec
and the file ops meet in one place, and the meta-table seed marker is
the whole story. The trait stays silent about provenance, that
silence is the design, but the posture rides the frontend and the
backend together, and no assembly may assume one posture for every
backend.

| choice | the implementation | new code |
|---|---|---|
| local direct | `LocalSandbox`: processes rooted at a host dir | small |
| bwrap | `rhema-sandbox-bwrap`: the same `FsRoot`, the local exec body behind a `bwrap` argv. Three host-access modes: `none` (system tree ro, private home under `/tmp`, no host home, the two skill trees ro at their host paths), `ro` (whole host ro, masks over the config, secret store, session cache, and credential dirs; the workspace and runtime root rw), and `rw` (whole host rw with the same masks). `network: false` unshares the net namespace. Availability is a real one-command sandbox, not `--version`: kernels that deny user namespaces answer the latter and refuse the former. | one wrapper |
| container, v1 | the `docker` CLI: bind-mount posture = `FsRoot` + `docker exec`; copied posture = `docker cp` | medium |
| container, later | the Engine API over the unix socket, behind its own seam (the `SandboxApi` precedent) | medium |
| LXD / Incus | `rhema-sandbox-lxd`: one driver, two instance types. A container takes the docker bind-mount posture (`lxc exec` prefix, a `disk` device mapping the host root in) or the fs-disjoint one via `lxc file`; a `--vm` instance is the same driver with a launch flag, and the first true isolation tier in the offer | medium |
| VM / microVM, hosted | an image running `rhema-sandboxd`, packaging, not code | ~zero |
| microVM, local | `rhema-sandbox-ecrou`: one boot per command through the `ecrou` CLI, the workspace a 1:1 `-v`, output a `--capture` file pair tailed into the live-line pump | medium |
| SSH | daemonless, and the client is built in (`russh`, no `ssh` binary assumed on the host): exec = `timeout --kill-after=5 N bash -c` over a session channel, live lines through the pump's semantics, files via remote `cat`/`tee`, seed via `git clone` or the tarball streamed raw to `tar -xzf -`; credential = key text from the caller, else agent, else config `IdentityFile`s; host keys `accept-new`; or `sandboxd` on the remote behind `ssh -L`, then it *is* `HttpSandbox` | medium / zero |
| cloud sandboxes | `SandboxDo` (transport unchanged, types from `protocol.rs`); `VercelSandbox` (the vendor adapter, kept) | done |

Kill semantics: backends without a per-command kill API (docker exec
among them) run every command under `timeout --kill-after=5 N bash -c …`,
the shim's trick, so `ExecRequest::timeout` stays the single knob
everywhere. The prefix is the intended winner, but no backend trusts
it alone: every exec route also carries a host-side wall clock at the
budget plus a fixed grace (`EXEC_GRACE`, 10 s — the remote kill's 5 s
plus propagation), so a hung `docker exec`, a stuck transport, or an
ssh channel that never answers ends on time anyway: the local child
is killed, an ssh channel is dropped with its connection, and the
model reads the same `timed_out` the prefix's exit 124 produces.
Budgets are whole seconds at every boundary — the prefix's `N`, the
wire's `timeout_secs`, the timeout report a model reads: sub-second
spells cannot floor into a prefix's `timeout 0`, which is no timeout
at all; the seconds are ceiled, `500ms` reads as 1. Live output is a transport property: local and SSH pump real
lines today; HTTP-family backends deliver at completion until a
streaming shape exists (§8).

## 5. `rhema-code`: choosing where `bash` runs

The choice is the `ProviderChoice` pattern applied to machines: a
`SandboxChoice` (`local | bwrap | docker | lxd | ecrou | ssh`) with
`from_stored`/`stored_name`; a `sandbox` section in `rhema-config`
(`kind`, `url`, token reference); per-workspace memory beside the
remembered profile (`last_sandbox_in`/`note_sandbox_in`); a TUI picker
cloned from `ProfileScreen`; and availability probing like
`startup_profile`, the offered list depends on the machine (a docker
socket present, `lxc` answering, `ecrou probe` green, `bwrap` building
a real sandbox, `ssh` configured).
`RHEMA_SANDBOX` overrides the stored kind, the env-wins convention
`RHEMA_PROVIDER` set. The TUI's `/sandbox` completes the built-in
instances (`local` always, `bubblewrap` when the probe offers it) and
the session profile's configured instances (`sandbox_instances`, the
same rows the Sandbox page edits). A profile switch re-resolves
`bash`'s home from the profile moving in, its own section,
offered-gated, local when it names nothing, never the previous
profile's choice or the workspace memory.

Assembly has two paths, and the split is the one the cloud already drew:

- **`local`** is today's fast path, unchanged: `ShellTools::new` → the
  local process executor. No choice made, no new code runs.
- **every other kind** builds an `Arc<dyn Sandbox>`, seeds it, and wraps
  it in `ShellSandbox` for `HostAgentConfig.tools`. The workspace
  becomes the sandbox-side path (the named directory for the mount and
  ssh postures, the protocol family's own root for the cloud
  frontends); skill *sources*
  are read host-side as today, skill *bodies* are written into the
  sandbox through `seed_workspace`; the base SYSTEM.md follows the
  skills.

What stays host-side in every mode is already host-side: credentials and
profiles (`rhema-config`), session history (`$XDG_CACHE_HOME/rhema/
sessions`, verified, not workspace-relative), the clipboard, the TUI
itself. That is the whole migration for `rhema-code`: no state moves;
only the tool's executor and the prompt's workspace string change.

The v1 set `rhema-code` ships is
`local | bwrap | docker | lxd | ecrou | ssh`. bwrap is the light tier:
the same `FsRoot` and local exec body, one `bwrap` argv in front,
the workspace and the runtime root writable, the rest of the machine
read-only, read-write, or absent (`none`, the system tree only), the
credential and session paths masked, and the network optionally
unshared. It is a process and filesystem boundary, not a kernel
boundary: the command runs as the same uid on the same kernel.
Because every exec gets a fresh PID namespace, a session that needs a
daemon starts a detached keeper once, and later commands reach it
through the session runtime dir. The keeper omits
`--die-with-parent`; `rjob shutdown` is its stop. The
pinned page row runs the section's posture (read-only by default); the
add dialog's bubblewrap form and `config.yaml` cover the rest. lxd
landed as one driver and a launch flag, containers and `--vm`
instances alike (§9): `rhema-sandbox-lxd` execs through `lxc exec`,
mounts a `disk` device 1:1 for the container posture, and rides
`lxc file` attached for the VM one. ecrou is the local microVM tier:
`rhema-sandbox-ecrou` boots one machine per command, shares the
workspace at its own host path 1:1, and tails the capture files for
live lines, the machine exists for the length of the command, so
there is nothing to stand up, provision, or stop; the seed is the
whole assembly, and the timeout prefix is the kill (§9). ecrou
landed with zero trait change, that is the test the abstraction has
to pass (§2), now answered once. bubblewrap landed the same way, with
one deliberate exception: the local crate exposes a command-wrapper
seam so the backend reuses its spawn, pump, caps, and exit
classification instead of copying them; the new crate owns only the
argv. nsjail would reuse the same seam.
SSH ships daemonless first: zero setup on the far
end is the mode's reason to exist, and the client is built in
(`russh`), so the mode holds on a host with no `ssh` binary either;
tunnel-plus-`sandboxd` is the documented fast path. The instance is prepared, not assumed: the
ensure step provisions a standard tool set, git, ripgrep, fd-find,
jq, sd, curl, python3, build-essential, once per instance,
marker-gated and idempotent, so a stock image arrives ready for the
bash tool's sessions. A failed provisioning is a degraded sandbox,
not a dead one: the session runs, and the tools say what exists
when probed; the absent marker retries on the next assembly. Exec
runs as the workspace's owner, the instance's uid map and the
`--user` flag name the pair the tree answers to, and an empty cwd
lands at the workspace, not the instance's default directory.

The choice UI is an instance list, not a kind list: the host's own
`local` row, then the named instances the config stores, a user's
name over a kind and that kind's one target, then the add row. The
add dialog offers bubblewrap, which opens a form for the host mount
(`none`, `ro`, `rw`) and the shared network, then docker, lxd, and
ecrou; ssh stays out of the picker, not absent from
the contract, just honest about its standing (its working tree has no
carry story yet, §8). The dialog asks for no target, because the
concrete name is the workspace's to set,
derived at assembly time and stable across sessions. Pinning a
target, an existing container, an LXD VM, a host, is config.yaml's
edit. What is configured still shows and still runs: a stored ssh
instance lists with its not-offered mark, and `/sandbox <kind>`
takes it when the probe offers it. Enter runs the row's instance,
the section's active pointer names it, so two instances of one kind
switch without touching the kind. `d` asks first, the confirm says
"Are you sure you want to delete this instance?", and `y` removes it,
the active pointer going with it. On the bubblewrap form, left/right
or enter changes the row under the cursor, and enter on the centered
`Ok` row submits.
The bar for a kind joining the add dialog is a story, not a
checkbox.

On safety, plainly: `local` and the mount postures are process hygiene,
not security boundaries; copied containers and VMs are the real tiers.
v1 does not couple the approval policy to the sandbox choice, today
every `rhema-code` mode auto-approves, and changing that is the approval
UX's question (§8), and the gate stays installed in every mode either
way.

## 6. How we know it works

- `protocol.rs` pins the shapes with literal-JSON tests (the `wire`
  precedent). `SandboxDo` adopts the shared types; its existing offline
  tests catch any drift.
- `http.rs` + `server.rs`: one loopback integration test, spawn
  `sandboxd` on an ephemeral port, drive exec (success, timeout,
  nonzero exit), seed (git and tarball), get/put, a wrong token, and a
  stream cap. The client↔server contract is exercised, not asserted.
- `fsroot.rs`/`local.rs`: unit tests for path mapping, `..` traversal
  refusal in both directions, and seeding into the root.
- The offline e2e keeps its shape: `ScriptedSandbox` + `MockProvider`,
  now from the sandbox crate's `mock` feature, the same suite the
  cloud frontends inherit from.
- `VercelSandbox` keeps its `SandboxApi`-seamed offline tests unchanged.

## 7. Rollout (historical)

Per-scope commits (AGENTS.md); each lands green.

1. `feat(sandbox): extract the Sandbox seam into rhema-sandbox`, move
   the trait, the types, `ShellSandbox`, `ScriptedSandbox`; cloud-agent
   re-exports. Zero behavior change.
2. `feat(sandbox): pin the sandbox wire protocol`, `protocol.rs` and
   its shape tests.
3. `feat(sandbox): the HTTP sandbox client`, `http.rs`, feature
   `client`.
4. `feat(sandbox): the local sandbox and the shared seeding`,
   `fsroot.rs`, `local.rs`, `seed.rs`, the traversal tests.
5. `feat(sandbox): rhema-sandboxd`, `server.rs` and the loopback test.
6. `feat(deploy): the rhema-sandboxd image`, a Dockerfile beside
   `deploy/docker/`.
7. `feat(cloudflare-code): select the sandbox backend from the
   environment`, `SANDBOX_BACKEND=cloudflare|http`; `SandboxDo` over
   the shared protocol types; the shim and the containers-beta config
   become optional under `http`.
8. `feat(vercel-agent): select the sandbox backend from the
   environment`, `SANDBOX_BACKEND=vercel|http`.
9. `feat(rhema-code): the sandbox choice`, `SandboxChoice`, the config
   section, per-workspace memory, the picker, seeding on non-local
   kinds, README.
10. `docs: the sandbox seam and the execution choice`, SPEC.md §12,
    AGENTS.md scope entries.

Phases 1-2 are pure motion plus naming and de-risk everything after;
phase 7 delivers the stated goal (a DO with `bash` on arbitrary
infrastructure); phase 9 is the one users see.

## 8. Explicitly not decided here

- **Streaming:** the shape (SSE, chunked replies, a ws upgrade) and
  whether it rides the trait (a second exec entry point) or the
  transport. The callback contract already anticipates it.
- **`sandboxd` lifecycle:** workspace GC/TTL, concurrency limits, the
  `--no-gc` posture for dedicated boxes. The shim inherits eviction from
  Cloudflare; a standalone daemon needs its own answer.
- **Transport security:** TLS fronting vs mTLS for a `sandboxd` on an
  untrusted network; the token is a bearer secret and nothing more.
- **Protocol versioning:** shapes are pinned by tests; a version route
  or header waits for a second incompatible consumer.
- **Approval defaults per isolation tier:** today local auto-approves
  while the cloud default is deny-all; tiering that is the approval
  UX's decision, not this spec's.
- **Cross-cloud resume:** a session checkpointed in DO storage resuming
  against Vercel's Postgres is Store portability, not sandboxing.
- **The sync story for ssh:** the seed now carries the working tree
  (the tarball streams raw to a remote `tar -xzf -`, binary-safe, no
  base64 hop), what is still open is the *sync*: a git-remote sync,
  an rsync/tar push at startup and on demand, or `sandboxd` behind
  `ssh -L` (then the protocol's `put`/`get` IS the story). Until one
  lands, ssh stays daemonless exec with seeded files, honest about
  not mirroring the working tree.

## 9. Decisions

- **An own crate, not `rhema-core` or `rhema-bash`**, SPEC.md §0
  commits the engine to "does not sandbox"; and `rhema-bash` rides into
  every consumer (memory, acp, subagents), where axum/reqwest would
  follow or drown the crate in feature gates. The provider family is
  the shape to copy: a contract crate, per-backend adapters beside it.
- **The wire protocol is the shim's surface, promoted**, it is already
  specified, already spoken by one client and one server, and already
  handles the hard parts (token, caps, timeouts). A second protocol
  would be a worse version of adopting this one.
- **Backend selection rides deployment env, not `SessionConfig`**, the
  sandbox is a deployment decision; and a per-session client-chosen URL
  is an SSRF on a server that executes commands.
- **`rhema-code` keeps the direct local fast path**, the zero-flag
  invocation must not grow a sandbox abstraction in its hot path; the
  choice machinery engages only non-local kinds.
- **`VercelSandbox` stays**, it is a legitimate per-vendor adapter (the
  `rhema-provider-anthropic` of sandboxes); it just stops being the
  only choice its frontend can make.
- **v1 output may arrive buffered**, the trait contract already allows
  it; live lines are a transport property, and the callback is the seam
  that receives them when a streaming shape lands.
- **SSH ships daemonless first**, zero remote setup is the mode's
  reason to exist; tunnel-plus-`sandboxd` is documented as the fast
  path, not required plumbing.
- **The ssh client is built in, not shelled out**, a host that
  cannot exec `ssh` (a daemon on a minimal cloud image) still
  reaches a box; the destination still resolves through the user's
  own ssh config and the credential hunt still reads OpenSSH's
  order (explicit key, agent, key files), so nothing about "zero
  setup" changes. The credential can ride the caller's store as key
  text (`with_private_key`, the claw's settings table is that
  store), no file to stage. Host keys run `accept-new`, the
  daemon-friendly reading of OpenSSH's default, a daemon cannot
  hold the "are you sure" prompt; a key that disagrees with a
  stored entry refuses, and the refusal names the `known_hosts`
  line.
- **The `timeout` prefix, not kill APIs**, uniform `ExecRequest::
  timeout` semantics across backends that lack a per-command kill; the
  shim has run the pattern in production shape.
- **No approval coupling in v1**, the gate stays installed everywhere;
  tiering defaults per isolation would change two variables where this
  design changes exactly one (where `bash` runs).
- **VMs are packaging**, if an isolation tier costs no client code,
  the abstraction is right; the success test is that §4's "later" rows
  need no trait change.
- **Both workspace postures stay first-class**, copy-in (the laptop
  folder carried to the sandbox: the mount, `docker cp`, the protocol's
  `put`/`get`, ssh's story still to land) and native (the DO's storage
  IS the workspace; copying there is meaningless). The seam serves
  both; an assembly that assumes one posture everywhere is wrong.
- **LXD is one driver and a launch flag, not two kinds**, `lxc exec`
  and `lxc file` speak to containers and `--vm` instances alike, so
  the instance type lives in the lxd config section, not in the choice
  vocabulary. The VM type is the point: local and mounts are process
  hygiene, and an LXD VM is the strongest isolation tier a
  `rhema-code` host can offer without a cloud.
- **ecrou is a per-command machine, not a managed instance**, one
  boot per exec makes the machine's whole lifecycle the exec's, so
  the assembly has no ensure step, no provision, and no stop; the
  cross-process lock only serializes the seed, and the derived
  instance name keys that lock, not a listable instance. The workspace
  share is 1:1 at its own host path (the model's absolute paths are
  the same strings on both sides), and the skills ride the seed
  instead of a read-only mount: the snap ecrou ships in is confined
  and cannot see the config directory a mount would name, nor the
  host's `/tmp`, which is a private per-run tmpfs inside the snap, so
  the capture scratch roots in the snap's own durable area and any
  `/tmp`-rooted share is refused loudly rather than silently sharing
  an empty tree.

  The machine's tools are the image's business, not rhema's: the
  sandbox consumes a rhema-ready base image, an OCI reference
  built and hosted outside this tree, digest-pinned in the config,
  and no assembly ever runs a package manager inside a machine. The
  git identity is the one thing rhema stages per exec (the flattened
  `.rhema/git/config` and its `GIT_CONFIG_GLOBAL` pair); it carries
  the host's user across whatever image is named. Project-specific
  dependencies are the workspace's business, and only the shares
  persist: ecrou 0.3 boots one machine per command and throws the
  rootfs away with it, so `apt install` is gone by the next exec.
  `--persist` never shipped in ecrou, in any tag; the backend passed
  it anyway and every exec paid for the refusal. Persistence returns
  only through a control-mode machine (`ecrou run --control`, one
  machine alive on a host socket, one EXEC channel per command), and
  `sandbox.persist` stays parsed and unsupported until that keeper
  exists. The one-command posture is the whole contract meanwhile:
  one boot per exec, the budget and kill unchanged.
  Availability
  is `ecrou probe`, the dlopen-and-KVM check, and a stale binary
  surfaces in-band at the first exec, as an unavailable sandbox.
- **The settings page is an instance list**, the host's `local`
  row, the pinned `bubblewrap` row (the section's posture, read-only by
  default, never a stored instance), the stored instances, the add row
  last. Each instance is at least two lines: its name and stored fact,
  then what it allows and what it prevents. The add dialog advertises
  bubblewrap and its posture form, then the ready kind set (docker,
  lxd, ecrou)
  while ssh and http instances stay addable through `config.yaml`,
  where they list with their marks like any other. The UI's silence is
  a feature-status statement, not a capability one: `/sandbox <kind>`
  still runs a configured kind the probe offers, enter runs a stored
  instance through the section's active pointer, and `d` removes the
  instance outright, record and pointer, never the stored kind.
