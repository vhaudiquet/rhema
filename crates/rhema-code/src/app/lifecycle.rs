//! The turn's life: begin, track, cancel, end, and the UI events
//! and ticks that carry it. Effects that touch the runtime come back
//! to the runner from here.

use super::*;

impl App {
    /// Handles one event from the turn/fetch tasks.
    pub fn on_event(&mut self, event: UiEvent) -> Vec<Effect> {
        match event {
            UiEvent::Engine(owned) => {
                self.price_step(&owned);
                self.track_phase(&owned);
                self.transcript.apply(&owned);
                Vec::new()
            }
            UiEvent::ModelsLoaded {
                why,
                result,
                remaining,
            } => self.on_models_loaded(why, result, remaining),
            UiEvent::LoginUpdate(update) => self.on_login_update(update),
            UiEvent::ApprovalRequested { call } => {
                if self.turn.decline_all {
                    // Esc declined the rest of the turn: answer without a
                    // modal so the blocked turn task keeps going.
                    self.turn.answer(false);
                } else {
                    self.turn.pending_approval = Some(call);
                }
                Vec::new()
            }
            UiEvent::SessionsListed {
                request,
                all,
                result,
            } => {
                self.land_sessions_listed(request, all, result);
                Vec::new()
            }
            UiEvent::SessionResumed { path, result } => {
                self.land_resume(&path, result);
                Vec::new()
            }
            UiEvent::ClipboardGrabbed { grab } => {
                // The read ran off the key handler. A dialog that asked
                // for the paste takes the text on its own line, one
                // control characters filtered out; the chat takes the
                // rest, images included. The chat has no notice channel
                // of its own, so its answer lands here.
                match grab {
                    crate::screens::clipboard::Grab::Text(text) if self.dialog_takes_paste() => {
                        self.on_paste(&text);
                    }
                    grab => {
                        if let ChatAction::Notice { text } = self.chat.paste_grab(grab) {
                            self.push_notice(&text);
                        }
                    }
                }
                Vec::new()
            }
            UiEvent::UsageLoaded { provider, result } => {
                // Err or a switched-away backend both degrade to a
                // smaller badge, never to a stale figure.
                self.subscription = result.ok().map(|allowance| (provider, allowance));
                Vec::new()
            }
            UiEvent::ProviderUsageLoaded {
                profile,
                instance,
                request,
                result,
            } => {
                let key = (profile, instance);
                if self
                    .provider_usage
                    .get(&key)
                    .is_some_and(|usage| usage.request == request)
                {
                    self.provider_usage.insert(
                        key,
                        ProviderUsage {
                            request,
                            status: ProviderUsageStatus::Loaded(result),
                        },
                    );
                    self.sync_provider_usage_page();
                }
                Vec::new()
            }
            UiEvent::SandboxAssembled { choice, result } => {
                self.assembling = None;
                match result {
                    Ok(assembled) => {
                        self.replace_sandboxed(Some(assembled));
                        self.rebuild_for_sandbox(&format!(
                            "bash runs on {} now",
                            choice.stored_name()
                        ));
                    }
                    Err(err) => self.transcript.push_notice(&format!(
                        "the {} sandbox failed: {err}; bash stays on {}",
                        choice.stored_name(),
                        self.active_sandbox().stored_name()
                    )),
                }
                Vec::new()
            }
            UiEvent::Notice { text } => {
                // A warning the host raised between turns: the assembly,
                // the kit placement, a keeper. One line, no bubble.
                self.push_notice(&text);
                Vec::new()
            }
            UiEvent::TurnFinished {
                agent,
                result,
                steer,
            } => {
                // The turn just moved the account's counters; the badge
                // is only as good as its last fetch. A steered message
                // that raced the finish rides along as the next turn.
                let mut effects = self.end_turn(agent, result, steer);
                effects.push(Effect::FetchUsage);
                self.refresh_visible_provider_usage(&mut effects);
                effects
            }
            UiEvent::TurnCancelled { agent, steer } => {
                self.cancel_finished(agent, steer);
                let mut effects = vec![Effect::FetchUsage];
                self.refresh_visible_provider_usage(&mut effects);
                effects
            }
            UiEvent::UpdateChecked { result } => {
                self.update.check = crate::screens::UpdateCheck::Done(result);
                self.sync_update_page();
                // `/update` asked for the install in the same breath: a
                // newer release goes straight on from here, and anything
                // else says why it stops.
                if !self.update.install_after_check {
                    return Vec::new();
                }
                self.update.install_after_check = false;
                if self.update.update_available() {
                    self.update.install = crate::screens::UpdateInstall::Running;
                    self.sync_update_page();
                    return vec![Effect::InstallUpdate];
                }
                let notice = match &self.update.check {
                    crate::screens::UpdateCheck::Done(Ok(latest)) => {
                        format!("rhema {latest} is the newest release; nothing to install")
                    }
                    crate::screens::UpdateCheck::Done(Err(err)) => {
                        format!("the update check failed: {err}")
                    }
                    _ => "the update check failed".to_owned(),
                };
                self.transcript.push_notice(&notice);
                Vec::new()
            }
            UiEvent::UpdateInstalled { result } => {
                // The transcript carries the outcome too: a big
                // download outlives the page, and the notice is the
                // record the chat holds either way.
                let notice = match &result {
                    Ok(_) => "rhema updated, restart to run the new version".to_owned(),
                    Err(err) => format!("the rhema update failed: {err}"),
                };
                self.update.install = crate::screens::UpdateInstall::Done(result);
                self.sync_update_page();
                self.transcript.push_notice(&notice);
                Vec::new()
            }
        }
    }

    /// The redraw loop's per-tick work: subagent and background-job
    /// finishes reach the transcript and the model through one feed
    /// loop, the two feeds answer the same two takes, so the tick
    /// cannot tell them apart, and neither can the transcript. The
    /// delivery splits on the turn state, and the transcript record
    /// is the notification card either way:
    ///
    /// - while a turn runs, each detected finish lands as a card
    ///   right away, the finish's live line left the strip at the
    ///   same moment, so the card is the record, and the driver
    ///   delivers the pending lines itself, steering at the next
    ///   step boundary;
    /// - with no turn running, the tick delivers: it takes the
    ///   pending lines, subagent lines first, then background jobs',
    ///   the steering chain's order, records each undrawn finish as
    ///   its own card, and runs the joined text as the next turn's
    ///   prompt. The take retires the lines, so the driver's
    ///   turn-start drain does not repeat what the prompt already
    ///   said.
    ///
    /// A finish is delivered exactly once per line, and its card is
    /// recorded exactly once: the detection take owns the card, the
    /// delivery take owns the line. A finish the tick carded mid-turn
    /// that the driver never steered — minted after the turn's last
    /// step boundary, say — comes back after the turn ends as the
    /// idle prompt only, its card already standing. A job's steering
    /// drain consumes what it returns (the exit code was the whole
    /// message), and a subagent's is retired by the fetch or this
    /// take, the re-announce in between is the registry's crash
    /// durability, not a second delivery.
    pub fn on_tick(&mut self) -> Vec<Effect> {
        self.account_subagent_spend();
        self.drain_submission_writes();
        let promptable = !self.turn.running
            && !self.confirm_quit
            && self.agent.is_some()
            && self.assembling.is_none();
        let mut feeds: Vec<&dyn FinishFeed> = Vec::new();
        if let Some(handle) = self.subagents.as_ref() {
            feeds.push(handle);
        }
        if let Some(jobs) = self.jobs.as_ref() {
            feeds.push(jobs);
        }
        let mut lines: Vec<String> = Vec::new();
        for feed in feeds {
            // The record: one card per finish, at detection if a turn
            // runs, at delivery if the session is idle. This take
            // answers only the finishes not carded yet, so a delivery
            // that arrives after the detection never pushes its card a
            // second time.
            for line in feed.take_finished_lines() {
                self.transcript.push_notification(&line);
            }
            if promptable {
                // The delivery: everything still pending, carded here
                // or at detection, rides the next turn's prompt.
                lines.extend(feed.take_notifications());
            }
        }
        if !promptable || lines.is_empty() {
            return Vec::new();
        }
        let prompt = lines.join("\n");
        vec![Effect::StartTurn {
            text: prompt,
            images: Vec::new(),
            spans: Vec::new(),
        }]
    }

    /// Whether drawn content animates on the clock alone: the running
    /// turn's spinner and its elapsed time, the assembling card, the
    /// subagents' spinners, the background shells' ages. While one of
    /// these lives, the runner draws on its poll interval; with none,
    /// a frame waits for a change, and an idle session spends none.
    pub(crate) fn animates(&self) -> bool {
        self.turn.running
            || self.assembling.is_some()
            || !self.subagent_jobs().is_empty()
            || !self.job_entries().is_empty()
    }

    /// Retry a failed model fetch.
    pub(crate) fn retry_fetch(&mut self) -> Vec<Effect> {
        match &self.screen {
            Screen::Picker(_) => vec![Effect::FetchModels(FetchWhy::Refresh)],
            _ => Vec::new(),
        }
    }

    /// The runner accepted a turn: a fresh lifecycle state with the
    /// cancel flag and the approval answer channel wired, starting in
    /// the thinking phase.
    pub fn begin_turn(
        &mut self,
        cancel: tokio::sync::watch::Sender<bool>,
        steer: tokio::sync::mpsc::Sender<String>,
        answers: Option<ApprovalAnswerer>,
    ) {
        // A new turn starts clean: the previous turn's error line would
        // otherwise outrender this turn's spinner, and its retry offer
        // would point at a request that is no longer the last one.
        self.error = None;
        self.retryable = false;
        self.turn = TurnState::running(cancel, steer, answers);
        self.remember_profile();
    }

    /// Prices one finished step of a running turn into the session cost:
    /// every engine step is one billed model call, so the footer's figure
    /// covers the turn's whole tool chain and not only its last call,
    /// the dropped intermediate steps were where most of the spend sat.
    /// A provider's own bill wins over the catalog; a model the catalog
    /// cannot price adds nothing when the provider reported no bill.
    pub(crate) fn price_step(&mut self, owned: &OwnedEvent) {
        if let OwnedEvent::StepEnd { usage, .. } = owned {
            let cost = match usage.cost_usd {
                Some(cost) => cost,
                None => self
                    .current_model_pricing()
                    .map(|pricing| {
                        pricing.cost(
                            u64::from(usage.input_tokens),
                            u64::from(usage.output_tokens),
                            u64::from(usage.cached_input_tokens),
                        )
                    })
                    .unwrap_or(0.0),
            };
            self.session_cost += cost;
            // The turn task's sink may already have priced this very
            // step into the shared snapshot; never let the UI's copy
            // step the checkpoint's total backwards.
            self.accounting.raise_cost_to(self.session_cost);
        }
    }

    /// Prices the subagent spend the registry reported since the last
    /// pass into the session cost. Every background job's step is one
    /// billed model call, so the footer's figure covers the delegates
    /// beside the parent's own calls. A job may run on a different
    /// model than the session, so each entry prices by its own card,
    /// unless the provider reported its own bill. A model the catalog
    /// cannot price adds nothing when the provider reported no bill.
    /// Called every tick, and before a rebuild replaces the handle, so
    /// the last steps of a conversation that is being left still land.
    pub(crate) fn account_subagent_spend(&mut self) {
        let Some(handle) = self.subagents.as_ref() else {
            return;
        };
        let spend = handle.take_spend();
        let mut delta = 0.0;
        for (model, usage) in spend {
            if let Some(cost) = usage.cost_usd {
                delta += cost;
            } else if let Some(pricing) = self.model_pricing(&model) {
                delta += pricing.cost(
                    u64::from(usage.input_tokens),
                    u64::from(usage.output_tokens),
                    u64::from(usage.cached_input_tokens),
                );
            }
        }
        if delta != 0.0 {
            self.session_cost += delta;
            self.accounting.add_cost(delta);
        }
    }

    /// Tracks which phase a running turn is in, from the engine's own
    /// events: streaming is thinking, a tool call is processing. A result
    /// leaves the phase alone, the next call or step moves it, so the
    /// label never flickers between back-to-back commands. Reasoning
    /// deltas fill the preview buffer; real output or a tool call clears
    /// it, the thinking block vanishes once the answer starts. A
    /// running command's lines fill the tool preview; its result or the
    /// next call clears that. The provider's running usage tally lands
    /// in `usage` as it arrives: its prompt count already covers the
    /// whole conversation, so the footer's gauge moves with the stream
    /// instead of waiting for `StepEnd`.
    pub(crate) fn track_phase(&mut self, owned: &OwnedEvent) {
        // Any event ends a retry wait: the next attempt is speaking.
        // The announcement itself is what sets one.
        if !matches!(owned, OwnedEvent::RetryWait { .. }) {
            self.turn.retry_wait = None;
        }
        match owned {
            OwnedEvent::StepStart { .. } | OwnedEvent::TextDelta(_) => {
                self.turn.processing = false;
                self.turn.thinking.clear();
            }
            OwnedEvent::ThinkingDelta(delta) => self.turn.push_thinking(delta),
            // A tool call means a command runs. Its arguments often never
            // stream as deltas, so the label stays phase-only; the last
            // command's preview goes with it.
            OwnedEvent::ToolCallStart { .. } => {
                self.turn.processing = true;
                self.turn.thinking.clear();
                self.turn.clear_tool_output();
            }
            OwnedEvent::ToolOutputDelta { chunk, .. } => self.turn.push_tool_output(chunk),
            // A background subagent job reports through the registry
            // (the wire's handle), not through the call's own status
            // stream: the start call answers with its job id at once.
            OwnedEvent::ToolStatus { .. } => {}
            OwnedEvent::ToolResult { .. } => self.turn.clear_tool_output(),
            // A zero tally is a placeholder frame, not a measurement:
            // keeping the stale figure beats dropping the gauge to 0.
            OwnedEvent::Usage(usage) if context_tokens(usage) > 0 => {
                self.usage = Some(*usage);
                self.accounting.set_last_turn(Some(*usage));
            }
            OwnedEvent::RetryWait {
                error,
                delay,
                attempt,
                total,
            } => {
                self.turn.retry_wait = Some(TurnRetryWait {
                    error: error.clone(),
                    deadline: std::time::Instant::now() + *delay,
                    attempt: *attempt,
                    total: *total,
                });
            }
            _ => {}
        }
    }

    /// Cancels the running turn from the keyboard. The approval bridge
    /// blocks its thread on the answer, so a pending modal is released
    /// first; upcoming approvals are declined; then the flag flips and
    /// the turn task drops the future at its current await. The agent
    /// comes back in a `TurnCancelled`.
    pub(crate) fn cancel_turn(&mut self) {
        self.turn.answer(false);
        self.turn.decline_all = true;
        if let Some(cancel) = &self.turn.cancel {
            let _ = cancel.send(true);
        }
    }

    /// The turn task was cancelled from the keyboard: take the agent
    /// back, drop the turn's state, and mark the cutoff in the transcript.
    pub(crate) fn cancel_finished(
        &mut self,
        agent: Box<HostAgent>,
        mut steer: tokio::sync::mpsc::Receiver<String>,
    ) {
        self.transcript_stats = agent.transcript_stats();
        self.agent = Some(*agent);
        self.turn.finished();
        self.retryable = false;
        // The turn task's sink may have recorded a step's tally the UI
        // never saw as a streaming Usage event; the cancel checkpoint
        // carries the latest one.
        if let Some(last) = self.accounting.last_turn() {
            self.usage = Some(last);
        }
        self.sync_accounting();
        self.drain_submission_writes();
        self.drain_deferred_rebuild();
        self.transcript.push_notice("turn cancelled");
        // A steered message that raced the cancel goes back to the input:
        // the user stopped the turn, so the words are not spent.
        let mut restore = String::new();
        while let Ok(text) = steer.try_recv() {
            if !restore.is_empty() {
                restore.push('\n');
            }
            restore.push_str(&text);
        }
        // The queued chain dies with the turn the same way: unspent
        // words go back to the input, in order.
        while let Some(text) = self.pending_prompts.pop_front() {
            if !restore.is_empty() {
                restore.push('\n');
            }
            restore.push_str(&text);
        }
        if !restore.is_empty() {
            self.chat.insert_str(&restore);
        }
    }

    /// The turn task finished: take the agent back, record the usage or
    /// the error, and drop any stale modal (the turn cannot finish while
    /// an approval is unanswered, so a leftover modal means the answer
    /// channel is gone).
    pub(crate) fn end_turn(
        &mut self,
        agent: Box<HostAgent>,
        result: Result<ModelOutput, String>,
        mut steer: tokio::sync::mpsc::Receiver<String>,
    ) -> Vec<Effect> {
        self.transcript_stats = agent.transcript_stats();
        self.agent = Some(*agent);
        self.turn.finished();
        match &result {
            Ok(output) if output.usage.input_tokens > 0 || output.usage.output_tokens > 0 => {
                self.usage = Some(output.usage);
                self.accounting.set_last_turn(Some(output.usage));
            }
            _ => {
                // A final tally of zeros is a proxy that never wired
                // usage through, not a free turn: the gauge keeps the
                // last real figure, the sink's streamed or step tally.
                if let Some(last) = self.accounting.last_turn() {
                    self.usage = Some(last);
                }
            }
        }
        self.sync_accounting();
        self.drain_submission_writes();
        self.drain_deferred_rebuild();
        match result {
            Ok(output) => {
                self.retryable = false;
                // Silence is a symptom, not an answer: the usual cause is
                // a reasoning-only response, a thinking model spending
                // its whole output budget before any text started, and
                // the turn must not read as completed when nothing was
                // said.
                let said_something = output.message.content.iter().any(|content| {
                    matches!(content, Content::Text(text) if !text.is_empty())
                        || matches!(content, Content::ToolCall(_))
                });
                if !said_something {
                    self.push_notice(&format!(
                        "the model returned no content (stopped: {})",
                        Self::stop_words(&output.stop_reason)
                    ));
                }
                if output.stop_reason == StopReason::ToolUse {
                    self.push_notice("the turn hit its step limit; send a follow-up to keep going");
                }
            }
            Err(message) => {
                self.error = Some(message);
                self.retryable = true;
            }
        }
        // Messages sent in the finishing race sit in the returned
        // receiver: they run as the next turns, in order. The transcript
        // already carries their user lines from submit time. Only one
        // turn leaves per finish, the dispatch takes the agent once,
        // and a second StartTurn would find it gone, so the rest queue
        // on the app and each finish chains the next one out.
        while let Ok(text) = steer.try_recv() {
            self.pending_prompts.push_back(text);
        }
        let mut effects = Vec::new();
        if let Some(text) = self.pending_prompts.pop_front() {
            self.retryable = false;
            effects.push(Effect::StartTurn {
                text,
                images: Vec::new(),
                spans: Vec::new(),
            });
        }
        effects
    }

    /// The stop reason as the few words a notice names it by.
    pub(crate) fn stop_words(reason: &StopReason) -> String {
        match reason {
            StopReason::EndTurn => "end turn".to_owned(),
            StopReason::ToolUse => "tool use".to_owned(),
            StopReason::MaxTokens => "max tokens".to_owned(),
            StopReason::StopSequence => "stop sequence".to_owned(),
            StopReason::Other(other) => other.clone(),
            // The reasons grow across releases; the notice names the
            // reason it does not know.
            other => format!("{other:?}"),
        }
    }
}

/// One finish feed as the tick sees it. The subagent registry and the
/// background-shell poller expose the same two takes, so the tick's
/// loop, and the transcript it writes, cannot tell the feeds apart;
/// which feed a card came from is not a fact the transcript carries.
trait FinishFeed {
    /// The finish events detected since the last take, each as its
    /// notification line. Consuming: the card is the record.
    fn take_finished_lines(&self) -> Vec<String>;

    /// The pending notification lines, oldest first. Consuming: the
    /// take is the delivery.
    fn take_notifications(&self) -> Vec<String>;
}

impl FinishFeed for rhema_subagents::SubagentHandle {
    fn take_finished_lines(&self) -> Vec<String> {
        self.take_finished()
            .into_iter()
            .map(|finish| finish.line)
            .collect()
    }

    fn take_notifications(&self) -> Vec<String> {
        self.take_notifications()
    }
}

impl FinishFeed for crate::jobs::JobsHandle {
    fn take_finished_lines(&self) -> Vec<String> {
        self.take_finished()
            .into_iter()
            .map(|finish| finish.line)
            .collect()
    }

    fn take_notifications(&self) -> Vec<String> {
        self.take_notifications()
    }
}
