//! The vendor MCP-settings request and its JSON wire types.
//!
//! Standard ACP `mcpServers` remains client-owned and ignored. This
//! request edits the same local `McpStore` that rhema-code uses, so the
//! next agent assembly sees the same files, environment, and prompt.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use agent_client_protocol::{
    Error, JsonRpcMessage, JsonRpcRequest, JsonRpcResponse, UntypedMessage,
};
use rhema_config::{Home, SettingsDocument};
use rhema_runtime_kit::mcp::{McpConfig, McpServerEntry, McpStore};
use serde::{Deserialize, Serialize};

use super::App;

/// The vendor method name, identical on protocol v1 and v2.
pub const MCP_METHOD: &str = "_rs.rhema/mcp";

/// The ACP connection's MCP entries and persisted global settings.
/// One mutex keeps a response snapshot consistent with its store.
pub(crate) struct McpState {
    pub(crate) store: McpStore,
    document: SettingsDocument,
}

impl McpState {
    pub(crate) fn local(home: Option<&Home>, document: SettingsDocument) -> Self {
        let store = McpStore::local(home, &document.settings.disabled_mcp_servers);
        Self { store, document }
    }
}

/// One server entry on the vendor wire.
///
/// Unlike the stored JSON, `command` is an argv array or null. The
/// shared store accepts a string command when it reads existing files.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct McpEntryDto {
    /// The description disclosed to the model.
    #[serde(default)]
    pub description: String,
    /// The stdio program and its arguments, or null for HTTP.
    #[serde(default)]
    pub command: Option<Vec<String>>,
    /// Additional arguments for a bare stdio program name.
    #[serde(default)]
    pub args: Vec<String>,
    /// Environment values for a stdio server.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// The Streamable HTTP endpoint, or null for stdio.
    #[serde(default)]
    pub url: Option<String>,
    /// Headers for an HTTP server.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

impl fmt::Debug for McpEntryDto {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&McpServerEntry::from(self.clone()), f)
    }
}

impl From<McpEntryDto> for McpServerEntry {
    fn from(entry: McpEntryDto) -> Self {
        Self {
            description: entry.description,
            command: entry.command,
            args: entry.args,
            env: entry.env,
            url: entry.url,
            headers: entry.headers,
        }
    }
}

impl From<McpServerEntry> for McpEntryDto {
    fn from(entry: McpServerEntry) -> Self {
        Self {
            description: entry.description,
            command: entry.command,
            args: entry.args,
            env: entry.env,
            url: entry.url,
            headers: entry.headers,
        }
    }
}

/// Params for `_rs.rhema/mcp`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum McpRequest {
    /// Return the current snapshot without writing either config file.
    List {
        /// A live session on this ACP connection.
        #[serde(rename = "sessionId")]
        session_id: String,
    },
    /// Validate and insert or replace one server, then save the store.
    Put {
        /// A live session on this ACP connection.
        #[serde(rename = "sessionId")]
        session_id: String,
        /// The server's config key.
        name: String,
        /// The entry to store.
        entry: McpEntryDto,
    },
    /// Remove one server and its global mute, then save both configs.
    Remove {
        /// A live session on this ACP connection.
        #[serde(rename = "sessionId")]
        session_id: String,
        /// The server's config key.
        name: String,
    },
    /// Set or clear a server's global mute and refresh the store prompt.
    SetDisabled {
        /// A live session on this ACP connection.
        #[serde(rename = "sessionId")]
        session_id: String,
        /// The server's config key.
        name: String,
        /// True mutes the server, false unmutes it.
        disabled: bool,
    },
}

impl McpRequest {
    pub(crate) fn session_id(&self) -> &str {
        match self {
            Self::List { session_id }
            | Self::Put { session_id, .. }
            | Self::Remove { session_id, .. }
            | Self::SetDisabled { session_id, .. } => session_id,
        }
    }
}

impl JsonRpcMessage for McpRequest {
    fn matches_method(method: &str) -> bool {
        method == MCP_METHOD
    }

    fn method(&self) -> &str {
        MCP_METHOD
    }

    fn to_untyped_message(&self) -> Result<UntypedMessage, Error> {
        UntypedMessage::new(MCP_METHOD, self)
    }

    fn parse_message(method: &str, params: &serde_json::Value) -> Result<Self, Error> {
        if method != MCP_METHOD {
            return Err(Error::method_not_found());
        }
        // Serde errors can quote an invalid input value. Do not send
        // those details back: the value may be an env or header secret.
        serde_json::from_value(params.clone())
            .map_err(|_| Error::invalid_params().data("invalid MCP settings request"))
    }
}

impl JsonRpcRequest for McpRequest {
    type Response = McpSnapshot;
}

/// The full store snapshot returned by every vendor MCP action.
#[derive(Clone, Debug, Serialize, Deserialize, JsonRpcResponse)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub struct McpSnapshot {
    /// Every stored entry, keyed by server name, including invalid rows.
    pub servers: BTreeMap<String, McpEntryDto>,
    /// The globally muted server names.
    pub disabled: BTreeSet<String>,
    /// Validation notices from the shared MCP config fold, redacted.
    pub notices: Vec<String>,
    /// The store's current `mcp prompt` output.
    pub prompt: Option<String>,
}

fn redact_secrets(mut text: String, entries: &BTreeMap<String, McpServerEntry>) -> String {
    for entry in entries.values() {
        for secret in entry.env.values().chain(entry.headers.values()) {
            if !secret.is_empty() {
                text = text.replace(secret, "[redacted]");
            }
        }
    }
    text
}

fn snapshot(state: &McpState) -> McpSnapshot {
    let entries = state.store.entries().clone();
    let config = McpConfig::from_entries(&entries);
    let notices = config
        .notices
        .into_iter()
        .map(|notice| redact_secrets(notice, &entries))
        .collect();
    McpSnapshot {
        servers: entries
            .into_iter()
            .map(|(name, entry)| (name, McpEntryDto::from(entry)))
            .collect(),
        disabled: state.document.settings.disabled_mcp_servers.clone(),
        notices,
        prompt: state.store.prompt.clone(),
    }
}

fn save_settings(home: Option<&Home>, document: &SettingsDocument) -> Result<(), Error> {
    let home = home.ok_or_else(|| {
        Error::internal_error().data("cannot save MCP settings without a rhema home")
    })?;
    SettingsDocument::save_to(&home.config_file(), document)
        .map_err(|_| Error::internal_error().data("could not save MCP settings"))
}

fn update_disabled(
    state: &mut McpState,
    home: Option<&Home>,
    disabled: BTreeSet<String>,
) -> Result<(), Error> {
    if state.document.settings.disabled_mcp_servers == disabled {
        return Ok(());
    }
    let mut document = state.document.clone();
    document.settings.disabled_mcp_servers = disabled.clone();
    save_settings(home, &document)?;
    state.document = document;
    state.store.set_disabled(disabled);
    state.store.reprobe();
    Ok(())
}

impl App {
    /// Applies one already session-checked vendor request on a blocking
    /// worker. The shared store owns entry validation and MCP persistence.
    pub(crate) fn apply_mcp(&self, request: McpRequest) -> Result<McpSnapshot, Error> {
        let mut state = self
            .mcp
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match request {
            McpRequest::List { .. } => {}
            McpRequest::Put { name, entry, .. } => {
                let entry = McpServerEntry::from(entry);
                if let Err(reason) = entry.resolve(&name) {
                    let entries = BTreeMap::from([(name, entry)]);
                    return Err(Error::invalid_params().data(redact_secrets(reason, &entries)));
                }
                let previous = state.store.entries().get(&name).cloned();
                state.store.insert(name.clone(), entry);
                if state.store.save_and_probe().is_err() {
                    if let Some(previous) = previous {
                        state.store.insert(name, previous);
                    } else {
                        state.store.remove(&name);
                    }
                    return Err(Error::internal_error().data("could not save MCP server config"));
                }
            }
            McpRequest::Remove { name, .. } => {
                let previous = state.store.entries().get(&name).cloned();
                if previous.is_some() {
                    state.store.remove(&name);
                    if state.store.save_and_probe().is_err() {
                        if let Some(previous) = previous {
                            state.store.insert(name.clone(), previous);
                        }
                        return Err(
                            Error::internal_error().data("could not save MCP server config")
                        );
                    }
                }
                let mut disabled = state.document.settings.disabled_mcp_servers.clone();
                disabled.remove(&name);
                update_disabled(&mut state, self.home.as_ref(), disabled)?;
            }
            McpRequest::SetDisabled { name, disabled, .. } => {
                let mut names = state.document.settings.disabled_mcp_servers.clone();
                if disabled {
                    names.insert(name);
                } else {
                    names.remove(&name);
                }
                update_disabled(&mut state, self.home.as_ref(), names)?;
            }
        }
        Ok(snapshot(&state))
    }
}

/// Validates the live session and runs the file and probe work off the
/// ACP dispatch reactor.
pub(crate) async fn handle_mcp(app: Arc<App>, request: McpRequest) -> Result<McpSnapshot, Error> {
    if !app.lock().contains_key(request.session_id()) {
        return Err(Error::invalid_params().data("unknown ACP session"));
    }
    tokio::task::spawn_blocking(move || app.apply_mcp(request))
        .await
        .map_err(|_| Error::internal_error().data("MCP settings task failed"))?
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use std::path::Path;

    #[cfg(unix)]
    pub(crate) fn home(dir: &Path) -> Home {
        use std::os::unix::fs::PermissionsExt;

        let home = Home::under_home(dir);
        let bin = home.home.join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let mcp = bin.join("mcp");
        std::fs::write(
            &mcp,
            "#!/bin/sh\nif [ \"$1\" = prompt ]; then\n  printf 'fake MCP prompt disabled=%s config=%s\\n' \"$MCP_DISABLED\" \"$MCP_CONFIG\"\nfi\n",
        )
        .unwrap();
        let mut permissions = std::fs::metadata(&mcp).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(mcp, permissions).unwrap();
        home
    }

    pub(crate) fn app(home: &Home, settings: rhema_config::Settings) -> App {
        App::new(crate::serve::AcpOptions {
            session_dir: Some(home.cache.join("acp-test-sessions")),
            mock_replies: Some(Vec::new()),
            config: Some(settings),
            home: Some(home.clone()),
            ..crate::serve::AcpOptions::default()
        })
    }

    pub(crate) fn entry() -> McpEntryDto {
        McpEntryDto {
            description: "Jira issues".to_owned(),
            command: Some(vec!["npx".to_owned(), "-y".to_owned(), "server".to_owned()]),
            args: Vec::new(),
            env: BTreeMap::new(),
            url: None,
            headers: BTreeMap::new(),
        }
    }

    pub(crate) fn list(session_id: &str) -> McpRequest {
        McpRequest::List {
            session_id: session_id.to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{app, entry, list};
    use super::*;
    use agent_client_protocol::ErrorCode;

    #[test]
    fn dto_json_uses_the_vendor_shape_and_sanitizes_parse_errors() {
        let raw = serde_json::json!({
            "sessionId": "ID",
            "action": "put",
            "name": "jira",
            "entry": {
                "description": "Jira issues",
                "command": ["npx", "-y", "server"],
                "args": [],
                "env": {"TOKEN": "env-secret"},
                "url": null,
                "headers": {}
            }
        });
        let request: McpRequest = serde_json::from_value(raw.clone()).unwrap();
        let McpRequest::Put {
            session_id,
            name,
            entry,
        } = &request
        else {
            panic!("the put action parses");
        };
        assert_eq!(session_id, "ID");
        assert_eq!(name, "jira");
        assert_eq!(
            entry
                .command
                .as_ref()
                .unwrap()
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["npx", "-y", "server"]
        );
        assert_eq!(serde_json::to_value(&request).unwrap(), raw);
        let message = request.to_untyped_message().unwrap();
        assert_eq!(message.method(), "_rs.rhema/mcp");

        let snapshot = McpSnapshot {
            servers: BTreeMap::from([("jira".to_owned(), entry.clone())]),
            disabled: BTreeSet::from(["jira".to_owned()]),
            notices: Vec::new(),
            prompt: None,
        };
        let encoded = serde_json::to_value(snapshot).unwrap();
        assert_eq!(encoded["servers"]["jira"]["env"]["TOKEN"], "env-secret");
        assert_eq!(encoded["disabled"], serde_json::json!(["jira"]));
        assert!(encoded["prompt"].is_null());

        let mut invalid = raw;
        invalid["entry"]["headers"] = serde_json::json!(["header-secret"]);
        let error = McpRequest::parse_message("_rs.rhema/mcp", &invalid).unwrap_err();
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
        let returned = format!("{error:?}");
        assert!(!returned.contains("env-secret"), "{returned}");
        assert!(!returned.contains("header-secret"), "{returned}");
    }

    #[cfg(unix)]
    #[test]
    fn snapshot_maps_the_shared_fold_and_redacts_notices() {
        let dir = tempfile::tempdir().unwrap();
        let home = test_support::home(dir.path());
        let config = home.config.join("mcp/config.json");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        std::fs::write(
            &config,
            r#"{"servers":{
                "stored":{"command":"fake","args":["--stdio"]},
                "ENV_SECRET":{"command":["fake"],"env":{"TOKEN":"ENV_SECRET"}},
                "HEADER_SECRET":{"command":["fake"],"headers":{"X-Token":"HEADER_SECRET"}}
            }}"#,
        )
        .unwrap();
        let app = app(&home, rhema_config::Settings::default());

        let snapshot = app.apply_mcp(list("session")).unwrap();
        assert_eq!(snapshot.servers.len(), 3);
        assert_eq!(
            snapshot.servers["stored"]
                .command
                .as_ref()
                .unwrap()
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["fake", "--stdio"]
        );
        assert!(snapshot.servers["stored"].args.is_empty());
        assert_eq!(snapshot.notices.len(), 2);
        assert!(snapshot.prompt.unwrap().contains("fake MCP prompt"));
        let notices = snapshot.notices.join("\n");
        assert!(!notices.contains("ENV_SECRET"), "{notices}");
        assert!(!notices.contains("HEADER_SECRET"), "{notices}");
        assert!(notices.contains("[redacted]"), "{notices}");
    }

    #[cfg(unix)]
    #[test]
    fn list_put_mute_and_remove_share_the_store_and_persist_global_mutes() {
        let dir = tempfile::tempdir().unwrap();
        let home = test_support::home(dir.path());
        let app = app(&home, rhema_config::Settings::default());
        let config_path = home.config.join("mcp/config.json");
        let settings_path = home.config_file();

        let listed = app.apply_mcp(list("session")).unwrap();
        assert!(listed.servers.is_empty());
        assert!(!config_path.exists(), "list created the MCP file");
        assert!(!settings_path.exists(), "list created the settings file");

        let mut put_entry = entry();
        put_entry
            .env
            .insert("TOKEN".to_owned(), "env-secret".to_owned());
        let put = app
            .apply_mcp(McpRequest::Put {
                session_id: "session".to_owned(),
                name: "jira".to_owned(),
                entry: put_entry,
            })
            .unwrap();
        assert_eq!(put.servers["jira"].description, "Jira issues");
        assert!(config_path.exists());
        let stored = std::fs::read_to_string(&config_path).unwrap();
        assert!(
            stored.contains("env-secret"),
            "the store did not persist the entry"
        );

        let muted = app
            .apply_mcp(McpRequest::SetDisabled {
                session_id: "session".to_owned(),
                name: "jira".to_owned(),
                disabled: true,
            })
            .unwrap();
        assert_eq!(muted.disabled, BTreeSet::from(["jira".to_owned()]));
        assert!(muted.prompt.unwrap().contains("disabled=jira"));
        let document = SettingsDocument::load_from(&settings_path).unwrap();
        assert_eq!(
            document.settings.disabled_mcp_servers,
            BTreeSet::from(["jira".to_owned()])
        );

        let config_before = std::fs::read_to_string(&config_path).unwrap();
        let settings_before = std::fs::read_to_string(&settings_path).unwrap();
        let config_modified = std::fs::metadata(&config_path).unwrap().modified().unwrap();
        let settings_modified = std::fs::metadata(&settings_path)
            .unwrap()
            .modified()
            .unwrap();
        app.apply_mcp(list("session")).unwrap();
        assert_eq!(
            std::fs::read_to_string(&config_path).unwrap(),
            config_before
        );
        assert_eq!(
            std::fs::read_to_string(&settings_path).unwrap(),
            settings_before,
            "list rewrote global settings"
        );
        assert_eq!(
            std::fs::metadata(&config_path).unwrap().modified().unwrap(),
            config_modified,
            "list touched the MCP file"
        );
        assert_eq!(
            std::fs::metadata(&settings_path)
                .unwrap()
                .modified()
                .unwrap(),
            settings_modified,
            "list touched global settings"
        );

        let unmuted = app
            .apply_mcp(McpRequest::SetDisabled {
                session_id: "session".to_owned(),
                name: "jira".to_owned(),
                disabled: false,
            })
            .unwrap();
        assert!(unmuted.disabled.is_empty());
        app.apply_mcp(McpRequest::SetDisabled {
            session_id: "session".to_owned(),
            name: "jira".to_owned(),
            disabled: true,
        })
        .unwrap();

        let removed = app
            .apply_mcp(McpRequest::Remove {
                session_id: "session".to_owned(),
                name: "jira".to_owned(),
            })
            .unwrap();
        assert!(removed.servers.is_empty());
        assert!(removed.disabled.is_empty());
        let document = SettingsDocument::load_from(&settings_path).unwrap();
        assert!(document.settings.disabled_mcp_servers.is_empty());
        let reloaded = McpStore::local(Some(&home), &BTreeSet::new());
        assert!(reloaded.entries().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn invalid_put_is_invalid_params_without_secret_values() {
        let dir = tempfile::tempdir().unwrap();
        let home = test_support::home(dir.path());
        let app = app(&home, rhema_config::Settings::default());
        let mut invalid = entry();
        invalid.url = Some("https://example.invalid/mcp".to_owned());
        invalid
            .env
            .insert("TOKEN".to_owned(), "env-secret".to_owned());
        invalid
            .headers
            .insert("X-Token".to_owned(), "header-secret".to_owned());

        let error = app
            .apply_mcp(McpRequest::Put {
                session_id: "session".to_owned(),
                name: "jira".to_owned(),
                entry: invalid,
            })
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
        let returned = format!("{error:?}");
        assert!(!returned.contains("env-secret"), "{returned}");
        assert!(!returned.contains("header-secret"), "{returned}");
        assert!(!home.config.join("mcp/config.json").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_unknown_session_is_invalid_params() {
        let dir = tempfile::tempdir().unwrap();
        let home = test_support::home(dir.path());
        let app = Arc::new(app(&home, rhema_config::Settings::default()));
        let error = handle_mcp(app, list("missing")).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::INVALID_PARAMS);
    }
}
