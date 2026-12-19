//! v1 → v2 conversion for the session config selects.
//!
//! The select-building logic (`config_selects`, the switch arms, the
//! command answers) is written once against the v1 types; v2's mirror
//! the same shape with `config_id` in place of `id`. Converting at the
//! wire edge keeps one source of truth for what a session advertises.

use agent_client_protocol::v1::schema::SessionConfigOption as V1Option;
use agent_client_protocol::v2::schema::{
    SessionConfigId, SessionConfigOption, SessionConfigOptionCategory, SessionConfigSelect,
    SessionConfigSelectOption, SessionConfigSelectOptions, SessionConfigValueId,
};

/// Converts a select's option list, description and meta included.
fn option_to_v2(
    v1: agent_client_protocol::v1::schema::SessionConfigSelectOption,
) -> SessionConfigSelectOption {
    SessionConfigSelectOption::new(v1.value.0.as_ref().to_owned(), v1.name)
        .description(v1.description)
        .meta(v1.meta)
}

/// Converts one config option, selects and booleans alike. A kind
/// with no v2 equivalent (there are none today) would drop it; the
/// schema is `#[non_exhaustive]`, so the arms carry catch-alls.
pub(crate) fn option_to_v2_option(v1: V1Option) -> Option<SessionConfigOption> {
    let kind = match v1.kind {
        agent_client_protocol::v1::schema::SessionConfigKind::Select(select) => {
            agent_client_protocol::v2::schema::SessionConfigKind::Select(SessionConfigSelect::new(
                SessionConfigValueId::new(select.current_value.0.as_ref().to_owned()),
                SessionConfigSelectOptions::Ungrouped(match select.options {
                    agent_client_protocol::v1::schema::SessionConfigSelectOptions::Ungrouped(
                        options,
                    ) => options.into_iter().map(option_to_v2).collect(),
                    // Rhema never advertises groups; a client that
                    // injects one still round-trips, flattened.
                    _ => Vec::new(),
                }),
            ))
        }
        agent_client_protocol::v1::schema::SessionConfigKind::Boolean(value) => {
            agent_client_protocol::v2::schema::SessionConfigKind::Boolean(
                agent_client_protocol::v2::schema::SessionConfigBoolean::new(value.current_value),
            )
        }
        // A future kind with no v2 twin drops the option; a client
        // that loses one picker entry keeps a working session.
        _ => return None,
    };
    let mut option = SessionConfigOption::new(
        SessionConfigId::new(v1.id.0.as_ref().to_owned()),
        v1.name,
        kind,
    )
    .description(v1.description);
    option.category = v1.category.and_then(|category| match category {
        agent_client_protocol::v1::schema::SessionConfigOptionCategory::Mode => {
            Some(SessionConfigOptionCategory::Mode)
        }
        agent_client_protocol::v1::schema::SessionConfigOptionCategory::Model => {
            Some(SessionConfigOptionCategory::Model)
        }
        agent_client_protocol::v1::schema::SessionConfigOptionCategory::ModelConfig => {
            Some(SessionConfigOptionCategory::ModelConfig)
        }
        agent_client_protocol::v1::schema::SessionConfigOptionCategory::Speed => {
            Some(SessionConfigOptionCategory::Speed)
        }
        agent_client_protocol::v1::schema::SessionConfigOptionCategory::ThoughtLevel => {
            Some(SessionConfigOptionCategory::ThoughtLevel)
        }
        _ => None,
    });
    Some(option)
}

/// Converts a whole select set, current values first rendered.
pub(crate) fn selects_to_v2(v1: Vec<V1Option>) -> Vec<SessionConfigOption> {
    v1.into_iter().filter_map(option_to_v2_option).collect()
}
