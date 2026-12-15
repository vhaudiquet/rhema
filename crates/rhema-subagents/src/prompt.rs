//! The one generic subagent's fixed identity: its name label, its step
//! budget, and the `SUBAGENT.md` system prompt embedded at build time.

/// The label a generic subagent's job carries in status lines,
/// notifications, and child descriptors.
pub const GENERIC_NAME: &str = "general-purpose";

/// The step budget one subagent run gets.
pub const MAX_STEPS: u32 = 256;

/// The subagent's system prompt: one plain markdown file, no
/// frontmatter and no discovery, appended to the parent's stamped
/// prompt.
pub const SYSTEM_PROMPT: &str = include_str!("../SUBAGENT.md");
