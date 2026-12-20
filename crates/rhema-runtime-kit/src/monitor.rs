//! Automatic finish notices and durable submission writes shared by frontends.

use rhema_subagents::SubagentHandle;
use serde::{Deserialize, Serialize};

use crate::jobs::JobsHandle;

/// The runtime feed that produced an automatic notice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AutomaticKind {
    /// A local or remote background shell job.
    Job,
    /// A delegated subagent.
    Subagent,
}

impl AutomaticKind {
    /// The stable spelling used in message annotations.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Job => "job",
            Self::Subagent => "subagent",
        }
    }
}

/// One finished-work announcement and the feed that produced it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutomaticNotice {
    /// The feed that produced the announcement.
    pub kind: AutomaticKind,
    /// The existing finish or notification line, unchanged.
    pub text: String,
}

/// The automatic notices delivered as one user prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutomaticPrompt {
    /// The notices in delivery order.
    pub notices: Vec<AutomaticNotice>,
}

impl AutomaticPrompt {
    /// Joins the notice lines with newlines for the model prompt.
    pub fn text(&self) -> String {
        self.notices
            .iter()
            .map(|notice| notice.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// A finish feed that can lend its existing lines to the automatic prompt.
pub trait FinishFeed {
    /// The kind stamped on notices from this feed.
    fn kind(&self) -> AutomaticKind;

    /// Takes the transcript finish lines, preserving the feed's delivery rules.
    fn take_finished_notices(&self) -> Vec<AutomaticNotice>;

    /// Takes the idle notification lines, preserving the feed's delivery rules.
    fn take_notification_notices(&self) -> Vec<AutomaticNotice>;
}

fn notices(kind: AutomaticKind, lines: impl IntoIterator<Item = String>) -> Vec<AutomaticNotice> {
    lines
        .into_iter()
        .map(|text| AutomaticNotice { kind, text })
        .collect()
}

impl FinishFeed for JobsHandle {
    fn kind(&self) -> AutomaticKind {
        AutomaticKind::Job
    }

    fn take_finished_notices(&self) -> Vec<AutomaticNotice> {
        notices(
            self.kind(),
            self.take_finished()
                .into_iter()
                .map(|finished| finished.line),
        )
    }

    fn take_notification_notices(&self) -> Vec<AutomaticNotice> {
        notices(self.kind(), self.take_notifications())
    }
}

impl FinishFeed for SubagentHandle {
    fn kind(&self) -> AutomaticKind {
        AutomaticKind::Subagent
    }

    fn take_finished_notices(&self) -> Vec<AutomaticNotice> {
        notices(
            self.kind(),
            self.take_finished()
                .into_iter()
                .map(|finished| finished.line),
        )
    }

    fn take_notification_notices(&self) -> Vec<AutomaticNotice> {
        notices(self.kind(), self.take_notifications())
    }
}

#[derive(Serialize)]
struct AutomaticAnnotation<'a> {
    automatic: bool,
    notices: &'a [AutomaticNotice],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredAutomaticPrompt {
    automatic: bool,
    notices: Vec<AutomaticNotice>,
}

/// Stores an automatic prompt under the `rhema` message annotation.
pub fn annotate_automatic(message: &mut rhema_core::Message, prompt: &AutomaticPrompt) {
    let annotation = AutomaticAnnotation {
        automatic: true,
        notices: &prompt.notices,
    };
    message.annotate(
        "rhema",
        serde_json::to_value(annotation).unwrap_or_default(),
    );
}

/// Reads a well-formed automatic prompt from the `rhema` message annotation.
///
/// Missing annotations, a false marker, unknown fields, and invalid notice
/// data all return `None`.
pub fn automatic_prompt(message: &rhema_core::Message) -> Option<AutomaticPrompt> {
    let stored: StoredAutomaticPrompt =
        serde_json::from_value(message.annotation("rhema")?.clone()).ok()?;
    if !stored.automatic {
        return None;
    }
    Some(AutomaticPrompt {
        notices: stored.notices,
    })
}

/// Drains observed starts and finishes into the session's durable ledger.
///
/// Remote job feeds only discard their ledger hints. This function writes the
/// session in memory and never saves it. The return value reports whether a
/// submission mutation changed the session.
pub fn drain_submissions(
    session: &mut rhema_core::Session,
    jobs: Option<&JobsHandle>,
    subagents: Option<&SubagentHandle>,
) -> bool {
    let mut changed = false;

    if let Some(handle) = subagents {
        for start in handle.take_starts() {
            let payload = serde_json::to_value(rhema_subagents::Payload {
                child: start.child,
                def: start.def,
                prompt: start.prompt,
                model: start.model,
            })
            .unwrap_or(serde_json::Value::Null);
            let at = rhema_submissions::now();
            if let Ok(record) =
                rhema_submissions::submit(session, rhema_subagents::kind::kind(), payload, at)
                && rhema_submissions::start(session, &record.id, at, None).is_ok()
            {
                changed = true;
            }
        }

        let settled = handle.take_settled();
        if !settled.is_empty() {
            let running: Vec<(
                rhema_submissions::SubmissionId,
                rhema_session_store::SessionId,
            )> = rhema_submissions::snapshot(session)
                .map(|snapshot| {
                    snapshot
                        .iter()
                        .filter(|record| {
                            record.kind.as_str() == rhema_subagents::kind::NAME
                                && record.status == rhema_submissions::Status::Running
                        })
                        .filter_map(|record| {
                            serde_json::from_value::<rhema_subagents::Payload>(
                                record.payload.clone(),
                            )
                            .ok()
                            .map(|payload| (record.id.clone(), payload.child))
                        })
                        .collect()
                })
                .unwrap_or_default();

            for finish in settled {
                let Some((id, _)) = running.iter().find(|(_, child)| child == &finish.child) else {
                    continue;
                };
                let at = rhema_submissions::now();
                let mut result = rhema_submissions::settle(session, id, finish.outcome.clone(), at);
                if result.is_err() {
                    rhema_submissions::retry(session, id, at).ok();
                    result = rhema_submissions::settle(session, id, finish.outcome.clone(), at);
                }
                if result.is_ok() {
                    changed = true;
                }
            }
        }
    }

    if let Some(jobs) = jobs {
        if jobs.is_remote() {
            let _ = jobs.take_started();
            let _ = jobs.take_finished_ids();
        } else {
            let running: Vec<String> = rhema_submissions::snapshot(session)
                .map(|snapshot| {
                    snapshot
                        .iter()
                        .filter(|record| {
                            record.kind.as_str() == rhema_bash::jobs::kind::NAME
                                && record.status == rhema_submissions::Status::Running
                        })
                        .filter_map(|record| {
                            serde_json::from_value::<rhema_bash::jobs::kind::Payload>(
                                record.payload.clone(),
                            )
                            .ok()
                            .map(|payload| payload.id)
                        })
                        .collect()
                })
                .unwrap_or_default();

            for started in jobs.take_started() {
                // A duplicate start for the attempt already in the ledger
                // is idempotent. A terminal record is an earlier attempt:
                // backends may reuse an id after a watcher restart.
                if running.contains(&started.id) {
                    continue;
                }
                let payload = serde_json::json!({
                    "tag": jobs.tag(),
                    "id": started.id,
                    "command": started.command,
                });
                let at = rhema_submissions::now();
                let kind = rhema_submissions::KindName::new(rhema_bash::jobs::kind::NAME)
                    .expect("the job kind name is valid");
                if let Ok(record) = rhema_submissions::submit(session, kind, payload, at)
                    && rhema_submissions::start(session, &record.id, at, None).is_ok()
                {
                    changed = true;
                }
            }

            let finished = jobs.take_finished_ids();
            if !finished.is_empty() {
                let running: Vec<(rhema_submissions::SubmissionId, String)> =
                    rhema_submissions::snapshot(session)
                        .map(|snapshot| {
                            snapshot
                                .iter()
                                .filter(|record| {
                                    record.kind.as_str() == rhema_bash::jobs::kind::NAME
                                        && record.status == rhema_submissions::Status::Running
                                })
                                .filter_map(|record| {
                                    serde_json::from_value::<rhema_bash::jobs::kind::Payload>(
                                        record.payload.clone(),
                                    )
                                    .ok()
                                    .map(|payload| (record.id.clone(), payload.id))
                                })
                                .collect()
                        })
                        .unwrap_or_default();

                for (id, backend_id) in running {
                    if finished.contains(&backend_id)
                        && rhema_submissions::settle(
                            session,
                            &id,
                            rhema_submissions::Outcome::Done,
                            rhema_submissions::now(),
                        )
                        .is_ok()
                    {
                        changed = true;
                    }
                }
            }
        }
    }

    changed
}

#[cfg(test)]
mod tests {
    use rhema_core::{Message, Session};
    use serde_json::json;

    use super::*;
    use crate::jobs::{JobFinished, JobStarted};

    #[test]
    fn automatic_annotation_round_trips_and_joins_text() {
        let prompt = AutomaticPrompt {
            notices: vec![
                AutomaticNotice {
                    kind: AutomaticKind::Job,
                    text: "job finished".to_owned(),
                },
                AutomaticNotice {
                    kind: AutomaticKind::Subagent,
                    text: "subagent finished".to_owned(),
                },
            ],
        };
        let mut message = Message::user("work finished");
        annotate_automatic(&mut message, &prompt);

        assert_eq!(
            message.annotation("rhema"),
            Some(&json!({
                "automatic": true,
                "notices": [
                    {"kind": "job", "text": "job finished"},
                    {"kind": "subagent", "text": "subagent finished"}
                ]
            }))
        );
        assert_eq!(automatic_prompt(&message), Some(prompt.clone()));
        assert_eq!(prompt.text(), "job finished\nsubagent finished");
        assert_eq!(AutomaticKind::Job.as_str(), "job");
        assert_eq!(AutomaticKind::Subagent.as_str(), "subagent");
    }

    #[test]
    fn automatic_annotation_rejects_absent_and_malformed_data() {
        let mut message = Message::user("ordinary prompt");
        assert_eq!(automatic_prompt(&message), None);

        let malformed = [
            json!(null),
            json!({}),
            json!({"automatic": false, "notices": []}),
            json!({"automatic": "true", "notices": []}),
            json!({"automatic": true, "notices": {},}),
            json!({"automatic": true, "notices": [], "extra": true}),
            json!({"automatic": true, "notices": [{"kind": "other", "text": "x"}]}),
            json!({"automatic": true, "notices": [{"kind": "job"}]}),
            json!({
                "automatic": true,
                "notices": [{"kind": "job", "text": "x", "extra": true}]
            }),
        ];
        for value in malformed {
            message.annotate("rhema", value);
            assert_eq!(automatic_prompt(&message), None);
        }
    }

    #[test]
    fn job_finish_feed_maps_lines_without_consuming_the_other_delivery() {
        let jobs = JobsHandle::stub_with_finished(vec![JobFinished {
            id: "job-1".to_owned(),
            command: "make test".to_owned(),
            exit_code: Some(0),
            line: "job finished".to_owned(),
        }]);

        assert_eq!(jobs.kind(), AutomaticKind::Job);
        assert_eq!(
            jobs.take_finished_notices(),
            vec![AutomaticNotice {
                kind: AutomaticKind::Job,
                text: "job finished".to_owned(),
            }]
        );
        assert_eq!(
            jobs.take_notification_notices(),
            vec![AutomaticNotice {
                kind: AutomaticKind::Job,
                text: "job finished".to_owned(),
            }]
        );
        assert!(jobs.take_finished_notices().is_empty());
        assert!(jobs.take_notification_notices().is_empty());
    }

    #[test]
    fn a_restarted_backend_id_gets_a_new_running_record() {
        let mut session = Session::default();
        let jobs = JobsHandle::stub(Vec::new());
        jobs.note_started(JobStarted {
            id: "backend-1".to_owned(),
            command: "make test".to_owned(),
        });
        drain_submissions(&mut session, Some(&jobs), None);
        jobs.note_finished(JobFinished {
            id: "backend-1".to_owned(),
            command: "make test".to_owned(),
            exit_code: Some(0),
            line: "job finished".to_owned(),
        });
        drain_submissions(&mut session, Some(&jobs), None);

        jobs.note_started(JobStarted {
            id: "backend-1".to_owned(),
            command: "make test again".to_owned(),
        });
        assert!(drain_submissions(&mut session, Some(&jobs), None));
        let snapshot = rhema_submissions::snapshot(&session).unwrap();
        assert_eq!(snapshot.len(), 2);
        assert_eq!(
            snapshot
                .iter()
                .filter(|record| record.status == rhema_submissions::Status::Done)
                .count(),
            1
        );
        let restarted = snapshot
            .iter()
            .find(|record| record.status == rhema_submissions::Status::Running)
            .expect("the restarted attempt is running");
        let payload: rhema_bash::jobs::kind::Payload =
            serde_json::from_value(restarted.payload.clone()).unwrap();
        assert_eq!(payload.command, "make test again");

        jobs.note_finished(JobFinished {
            id: "backend-1".to_owned(),
            command: "make test again".to_owned(),
            exit_code: Some(1),
            line: "job finished again".to_owned(),
        });
        assert!(drain_submissions(&mut session, Some(&jobs), None));
        let snapshot = rhema_submissions::snapshot(&session).unwrap();
        assert_eq!(
            snapshot
                .iter()
                .filter(|record| record.status == rhema_submissions::Status::Done)
                .count(),
            2,
            "the finish settles the new attempt, not the old terminal record"
        );
    }

    #[test]
    fn local_job_ledger_starts_and_finishes_a_record() {
        let mut session = Session::default();
        let jobs = JobsHandle::stub(Vec::new());
        jobs.note_started(JobStarted {
            id: "backend-1".to_owned(),
            command: "make test".to_owned(),
        });

        assert!(drain_submissions(&mut session, Some(&jobs), None));
        let snapshot = rhema_submissions::snapshot(&session).unwrap();
        assert_eq!(snapshot.len(), 1);
        let record = snapshot.iter().next().unwrap();
        assert_eq!(record.status, rhema_submissions::Status::Running);
        let payload: rhema_bash::jobs::kind::Payload =
            serde_json::from_value(record.payload.clone()).unwrap();
        assert_eq!(payload.id, "backend-1");
        assert_eq!(payload.command, "make test");
        assert_eq!(payload.tag, jobs.tag());
        assert!(!drain_submissions(&mut session, Some(&jobs), None));

        jobs.note_finished(JobFinished {
            id: "backend-1".to_owned(),
            command: "make test".to_owned(),
            exit_code: Some(0),
            line: "job finished".to_owned(),
        });
        assert!(drain_submissions(&mut session, Some(&jobs), None));
        let snapshot = rhema_submissions::snapshot(&session).unwrap();
        let record = snapshot.iter().next().unwrap();
        assert_eq!(record.status, rhema_submissions::Status::Done);
        assert_eq!(record.outcome, Some(rhema_submissions::Outcome::Done));
        assert!(!drain_submissions(&mut session, Some(&jobs), None));
    }
}
