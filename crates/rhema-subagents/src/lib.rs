//! rhema-subagents, the subagent extension.
//!
//! Delegation as one generic tool with three shapes. `subagent(prompt)`
//! **starts** a subagent, a fresh [`Agent`](rhema_core::Agent) on a
//! fresh [`Session`](rhema_core::Session): its own system prompt (the
//! parent's stamped prompt plus the one generic `SUBAGENT.md` prompt),
//! its own workspace tools, a bounded step loop, in the background, and
//! returns a job id at once; the job's report is announced to the model
//! by an automatic notification the driver appends, and the model
//! fetches it by calling `subagent(id)`. `subagent(id, prompt)`
//! **continues** a job that has stopped: the follow-up lands in the same
//! child session as a new turn, a fresh step budget is granted, and the
//! continuation announces its new finish into the id the model already
//! knows. The parent never sees the subagent's history, only the report,
//! and every shape lands in the parent's history like any tool result,
//! so commit-before-execute, revive-on-resume, and cancel-path repair
//! keep working unchanged (see `specs/rhema-subagents.md` and SPEC.md
//! §13).
//!
//! Jobs live in a [`registry`](crate::registry::Registry): ids, states,
//! the capped report cache, one cancel flag per job (escape stops the
//! main session, never a running subagent), and a concurrency cap past
//! which starts queue. A job that dies to the network fails
//! **transiently.** The retry ladder the provider rides is
//! background-tuned, and the frontend's retry command restarts what
//! still fails, in place, under its own id (see
//! [`registry::JobFailure`]). The registry is also the read surfaces:
//! the status subscription the UI renders one working line per job
//! from, the spend feed a frontend prices into its session cost, the
//! finish feed a frontend turns into transcript notices, and the
//! notifications, the driver drains them at step boundaries while a turn
//! runs, and a frontend with no running turn takes them to run as the
//! next turn's prompt. Jobs are bound to the agent's lifetime, dropped
//! with it. When the frontend attached a store, each job also writes a
//! real child session with its own descriptor and turn record, so the
//! report outlives the registry and an interrupted child can be resumed.
//!
//! Layout:
//! - [`prompt`]: the generic subagent's fixed name, step budget, and
//!   embedded `SUBAGENT.md` system prompt
//! - [`tools`]: `SubagentTools`, the `subagent` tool and the inner run
//! - [`registry`]: the job registry: ids, states, the cap, the
//!   subscription
//! - [`kind`]: the `subagent` submission kind: child sessions, adoption,
//!   recovery, the report read from disk
//! - [`wire()`]: the explicit `HostAgentConfig` helper frontends call
//!
//! The crate is an extension: it depends on the existing stack and
//! nothing depends on it. `rhema-core` is untouched.
#![forbid(unsafe_code)]

pub mod kind;
pub mod prompt;
pub mod registry;
pub mod tools;
pub mod wire;

pub use kind::{Descriptor, Payload, SubagentKind, child_id, is_child, is_child_of};
pub use prompt::{GENERIC_NAME, MAX_STEPS, SYSTEM_PROMPT};
pub use registry::{
    DEFAULT_MAX_RUNNING, JobFailure, JobFinished, JobStatus, MAX_JOBS, MIN_JOBS, Restarted, Started,
};
pub use tools::SubagentTools;
pub use wire::{SubagentHandle, extra_specs, wire, wire_at};
