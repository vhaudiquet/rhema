//! Usage accounting carried in a session and restored into its host agent.

use std::sync::PoisonError;

use rhema_core::{Session, Usage};
use rhema_host_agent::HostAgent;
use serde::{Deserialize, Serialize};

/// Cumulative model usage across every turn and delegate in a session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CumulativeUsage {
    /// Input tokens billed across all turns and delegates.
    #[serde(default)]
    pub input_tokens: u64,
    /// Output tokens billed across all turns and delegates.
    #[serde(default)]
    pub output_tokens: u64,
    /// Cached input tokens read across all turns and delegates.
    #[serde(default)]
    pub cached_input_tokens: u64,
}

/// The usage accounting a saved session carries across a resume.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageStats {
    /// The transcript's request, cache, and token counters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<rhema_transcript::TranscriptStats>,
    /// The transcript sections committed before the save.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_sections: Option<Vec<rhema_transcript::Section>>,
    /// The last finished turn's token accounting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_turn: Option<Usage>,
    /// Cumulative tokens, restored into a frontend's session meter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cumulative: Option<CumulativeUsage>,
}

/// Reads usage accounting from a session.
///
/// A null or malformed blob returns `None` so bad decoration cannot prevent a
/// session from loading.
pub fn from_session(session: &Session) -> Option<UsageStats> {
    if session.usage_stats.is_null() {
        return None;
    }
    serde_json::from_value(session.usage_stats.clone()).ok()
}

/// Restores saved transcript counters and sections into a host agent.
pub fn restore(agent: &mut HostAgent, saved: Option<&UsageStats>) {
    let Some(saved) = saved else {
        return;
    };
    if let Some(transcript) = &saved.transcript {
        agent.carry_transcript_stats(transcript);
    }
    if let Some(sections) = &saved.transcript_sections {
        agent.adopt_transcript_sections(sections.clone());
    }
}

/// Stamps prior and live usage accounting into a session.
///
/// Live transcript values replace saved values when they contain new work. A
/// fresh transcript keeps carried counters, and empty live sections fall back
/// to the saved sections. `last_turn` changes only when a new value is given.
pub fn stamp(session: &mut Session, agent: &HostAgent, last_turn: Option<Usage>) {
    let mut stats = from_session(session).unwrap_or_default();
    if let Some(mirror) = agent.transcript_mirror() {
        let transcript = mirror.lock().unwrap_or_else(PoisonError::into_inner);
        let live_stats = transcript.stats();
        let live_sections = transcript.saved_sections();
        if live_stats != rhema_transcript::TranscriptStats::default() || stats.transcript.is_none()
        {
            stats.transcript = Some(live_stats);
        }
        if !live_sections.is_empty() || stats.transcript_sections.is_none() {
            stats.transcript_sections = (!live_sections.is_empty()).then_some(live_sections);
        }
    }
    if last_turn.is_some() {
        stats.last_turn = last_turn;
    }
    session.usage_stats = serde_json::to_value(&stats).unwrap_or_default();
}

#[cfg(test)]
mod tests {
    use rhema_core::{
        EventSink, ModelOutput, ModelProvider, ModelRequest, ProviderError, Session, Usage,
    };
    use rhema_host_agent::{HostAgent, HostAgentConfig};
    use rhema_transcript::{Section, SectionOrigin, TranscriptStats, tree::Range};
    use serde_json::json;

    use super::*;

    struct NoProvider;

    #[rhema_core::async_trait]
    impl ModelProvider for NoProvider {
        async fn complete(
            &self,
            _req: ModelRequest,
            _sink: &mut dyn EventSink,
        ) -> Result<ModelOutput, ProviderError> {
            Err(ProviderError::Exhausted)
        }
    }

    fn agent() -> HostAgent {
        let config = HostAgentConfig {
            system: Some("test system".to_owned()),
            skills: Some(Vec::new()),
            ..HostAgentConfig::new(
                NoProvider,
                "test-model",
                std::env::temp_dir(),
                rhema_bash::AllowAll,
            )
        };
        HostAgent::new(config).expect("the test host agent builds")
    }

    fn saved_stats() -> UsageStats {
        UsageStats {
            transcript: Some(TranscriptStats {
                requests: 7,
                ..TranscriptStats::default()
            }),
            transcript_sections: Some(vec![Section {
                range: Range { id: 0, n: 2 },
                text: "saved section".to_owned(),
                origin: SectionOrigin::Extractive,
                pinned: Vec::new(),
            }]),
            last_turn: Some(Usage {
                input_tokens: 10,
                output_tokens: 5,
                cached_input_tokens: 2,
                cost_usd: None,
            }),
            cumulative: None,
        }
    }

    #[test]
    fn session_accounting_rejects_null_and_malformed_data() {
        let mut session = Session::default();
        assert_eq!(from_session(&session), None);

        session.usage_stats = json!("seven requests");
        assert_eq!(from_session(&session), None);
        session.usage_stats = json!({"last_turn": {"input_tokens": "many"}});
        assert_eq!(from_session(&session), None);

        session.usage_stats = json!({});
        assert_eq!(from_session(&session), Some(UsageStats::default()));
        assert_eq!(
            serde_json::to_value(UsageStats::default()).unwrap(),
            json!({})
        );
    }

    #[test]
    fn stamp_preserves_saved_stats_and_empty_live_sections_fall_back() {
        // A fresh mirror has no measurements of its own. The saved
        // counters survive even when the caller has not restored them
        // into that mirror yet.
        let agent = agent();
        let saved = saved_stats();
        let mut session = Session {
            usage_stats: serde_json::to_value(&saved).unwrap(),
            ..Session::default()
        };

        stamp(&mut session, &agent, None);
        assert_eq!(from_session(&session), Some(saved.clone()));

        let last_turn = Usage {
            input_tokens: 20,
            output_tokens: 8,
            cached_input_tokens: 4,
            cost_usd: Some(0.25),
        };
        stamp(&mut session, &agent, Some(last_turn));
        assert_eq!(
            from_session(&session),
            Some(UsageStats {
                last_turn: Some(last_turn),
                ..saved
            })
        );
    }

    #[test]
    fn restore_carries_saved_transcript_counters() {
        let mut agent = agent();
        let saved = saved_stats();
        restore(&mut agent, Some(&saved));
        assert_eq!(
            agent.transcript_stats().map(|stats| stats.requests),
            Some(7)
        );
        restore(&mut agent, None);
        assert_eq!(
            agent.transcript_stats().map(|stats| stats.requests),
            Some(7)
        );
    }
}
