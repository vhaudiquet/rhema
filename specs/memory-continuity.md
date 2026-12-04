# Memory: the session boundary, episodes, and the seed

Status: shipped 2026-12-02. Companion to `rhema-embedding.md`, which
covers recall inside a session. This one covers what survives the
context: how a session ends, what it leaves behind, and what the next
one starts with.

## The problem

A session never ended. `interactive:web` held 738 286 turn events grown
since October, and a reset would have deleted every trace except what
was explicitly saved. Continuity was a side effect of never starting
over. Semantic recall did not fix that: it gave the agent a better
search box while the next session still began as a stranger.

## The boundary

A session is the conversation in the hub record's `driver_state`. Three
keys now mark it, and `rhema-core` is untouched: `session_started_at`,
`last_turn_at`, and `seed`.

The first dispatch of a turn records `last_turn_at`. When the next turn
starts at least six hours after it (`RESET_AFTER` in `interactive.rs`),
the session closes before the turn runs:

1. one completion over the last 24 messages writes the episode;
2. the history clears, the record and the transcript stay;
3. the seed is computed from the episodes and the new session starts.

The check is lazy, at dispatch, so no timer exists to miss. A steer
round never resets; only round one does.

## The episode

Written by the model, not inferred from events. One completion with no
tools, the session's own provider and model, and a fixed instruction:
Done, Open, Decided, names and numbers, no preamble, 150 to 300 words.

The result lands through the ordinary store as a record:

- subject `session/<YYYY-MM-DD>`,
- tags `episode` and `session`,
- body `# Session <date>` then the model's text.

It is searchable like anything else, so the detail behind a seed line is
one `memory_search` away.

A failed close is not amnesia. The completion can error, return nothing,
or the write can fail; the history is then cleared anyway and the seed
falls back to the episodes already stored. The transcript is never
touched by any of this.

## The seed

The last three episode records, rendered as `## Where you left off` with
each subject as a heading and the body truncated to 1500 characters. It
is appended verbatim to the end of the system prompt.

Computed once, at session start, and stored under `seed` in
`driver_state`. Every dispatch of the session re-renders the same bytes,
so the provider prefix cache holds; a per-turn digest would break it on
every request.

A store with no episodes produces no section: a first session is still
a first session.

## Not in this slice

- The reset gap is a constant, not a setting. The settings card can
  carry it once there is a reason to change it.
- Open threads are whatever the episode says. There is no separate
  structured field, and no review queue for them.
- The close turn's tokens are not billed to the session's usage stats.
- A closed session's transcript stays viewable, but the UI does not mark
  the boundary yet.
