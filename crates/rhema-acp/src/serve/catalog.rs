//! The vendor catalog-refresh request.
//!
//! The model select returned by `session/new` and `session/resume` is a
//! snapshot of the provider listings at that moment. A client that opens
//! its model picker later asks for a fresh snapshot through this request
//! instead of re-rendering the stale select it already holds.
//!
//! The response carries the session's rebuilt config selects, so the
//! client's cached model select stays closed under the same protocol the
//! turn handlers use.

use agent_client_protocol::v2::schema::SessionConfigOption;
use agent_client_protocol::{
    Error, JsonRpcMessage, JsonRpcRequest, JsonRpcResponse, UntypedMessage,
};
use serde::{Deserialize, Serialize};

use super::App;
use super::selects_v2::selects_to_v2;

/// The vendor method name, identical on protocol v1 and v2.
pub const CATALOG_METHOD: &str = "_rs.rhema/catalog";

/// Params for `_rs.rhema/catalog`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CatalogRequest {
    /// A live session on this ACP connection.
    pub session_id: String,
}

impl JsonRpcMessage for CatalogRequest {
    fn matches_method(method: &str) -> bool {
        method == CATALOG_METHOD
    }

    fn method(&self) -> &str {
        CATALOG_METHOD
    }

    fn to_untyped_message(&self) -> Result<UntypedMessage, Error> {
        UntypedMessage::new(CATALOG_METHOD, self)
    }

    fn parse_message(method: &str, params: &serde_json::Value) -> Result<Self, Error> {
        if method != CATALOG_METHOD {
            return Err(Error::method_not_found());
        }
        serde_json::from_value(params.clone())
            .map_err(|_| Error::invalid_params().data("invalid catalog refresh request"))
    }
}

impl JsonRpcRequest for CatalogRequest {
    type Response = CatalogSnapshot;
}

/// The refreshed session selects returned by `_rs.rhema/catalog`.
#[derive(Clone, Debug, Serialize, Deserialize, JsonRpcResponse)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct CatalogSnapshot {
    /// The session's model and thinking selects, with the fresh catalog.
    pub config_options: Vec<SessionConfigOption>,
}

/// Re-fetches the provider catalogs and rebuilds one session's selects.
pub(crate) async fn refresh_catalog(
    app: std::sync::Arc<App>,
    request: CatalogRequest,
) -> Result<CatalogSnapshot, Error> {
    let session_id = request.session_id;
    let catalog = app.catalog().await;
    let (namespace, model, thinking, rows) = {
        let mut sessions = app.lock();
        let slot = sessions.get_mut(&session_id).ok_or_else(|| {
            Error::invalid_params().data(format!("unknown session {session_id:?}"))
        })?;
        // A provider outage must not wipe the rows the picker already
        // knows; the next successful refresh replaces them.
        if !catalog.is_empty() {
            slot.catalog_rows = catalog;
            let (context_size, pricing) =
                App::card_facts(&slot.catalog_rows, &slot.namespace, &slot.model);
            slot.context_size = context_size;
            slot.pricing = pricing;
        }
        (
            slot.namespace.clone(),
            slot.model.clone(),
            slot.thinking,
            slot.catalog_rows.clone(),
        )
    };
    let selects = app.config_selects(&namespace, &model, thinking, &rows);
    Ok(CatalogSnapshot {
        config_options: selects_to_v2(selects),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_request_wire_name_and_params() {
        let message = CatalogRequest {
            session_id: "s-1".to_owned(),
        };
        let untyped = message.to_untyped_message().unwrap();
        assert_eq!(untyped.method(), CATALOG_METHOD);
        assert!(CatalogRequest::matches_method(CATALOG_METHOD));
        let parsed = CatalogRequest::parse_message(
            CATALOG_METHOD,
            &serde_json::json!({ "sessionId": "s-1" }),
        )
        .unwrap();
        assert_eq!(parsed.session_id, "s-1");
        assert!(CatalogRequest::parse_message(CATALOG_METHOD, &serde_json::json!({})).is_err());
        assert!(
            CatalogRequest::parse_message("other", &serde_json::json!({ "sessionId": "s-1" }))
                .is_err()
        );
    }
}
