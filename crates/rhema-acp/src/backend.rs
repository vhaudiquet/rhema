//! Backend resolution: which provider instance and model serve ACP turns.
//!
//! The same startup resolution the headless one-shot performs, a
//! provider choice (flag, then `RHEMA_PROVIDER` over the stored
//! config), a model (flag, then stored, then the kind's fallback), and
//! whatever credentials the profile holds. `Ok(None)` means no
//! credential resolved: to the client that is `auth_required`, the one
//! honest answer. An `Err` names a configuration problem, nothing
//! configured, or a stored spelling that names no known kind; nothing
//! defaults to a provider the user never picked.

use std::sync::Arc;

use rhema_config::Profile;
use rhema_config::ProviderInstance;
use rhema_config::secrets::SecretStore;
use rhema_core::{ModelProvider, ProviderError};
use rhema_provider::ModelCard;
use rhema_provider_chatgpt::ChatGptCredentialStore;
use rhema_provider_registry::{Built, build};

/// The config spelling a stored or flagged kind reads as; anything
/// unknown is an error, not a default, see [`resolve`]. The provider
/// catalog owns the list, so a new adapter never needs an edit here.
fn known_kind(kind: &str) -> Result<&'static str, String> {
    rhema_config::provider_info(kind)
        .map(|info| info.name)
        .ok_or_else(|| format!("unknown provider kind \"{kind}\" in the stored config"))
}

/// The spelling a model choice uses for an instance name. This matches
/// the TUI picker: lowercase, with each whitespace run becoming one dash.
pub fn normalize_instance_name(name: &str) -> String {
    name.trim()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-")
}

/// The namespace a qualified model value carries: the normalized
/// instance name, or the provider kind for an environment-only backend.
pub fn model_namespace(instance: Option<&str>, provider: &str) -> String {
    instance.map_or_else(|| provider.to_owned(), normalize_instance_name)
}

/// A backend that can serve turns: which provider instance it rides on,
/// the provider implementation, and the model to run.
pub struct Resolved {
    /// The provider kind behind the agent, a config catalog name, or
    /// `"mock"` under the mock feature.
    pub kind: &'static str,
    /// The normalized instance name, or the kind when no instance is stored.
    pub namespace: String,
    /// The provider implementation behind the agent.
    pub provider: Arc<dyn ModelProvider>,
    /// The model every turn runs on.
    pub model: String,
}

/// One model a client's picker may pick: its provider kind, instance
/// namespace, and catalog row. A choice's value is `<namespace>/<card id>`.
#[derive(Debug, Clone)]
pub struct CatalogRow {
    /// The provider kind this model runs on.
    pub provider: &'static str,
    /// The normalized instance name, or the kind for an environment-only row.
    pub namespace: String,
    /// The model card as the listing hands it out.
    pub card: ModelCard,
}

impl CatalogRow {
    /// The value the model select advertises for this row.
    pub fn qualified(&self) -> String {
        format!("{}/{}", self.namespace, self.card.id)
    }
}

/// One catalog fetch target. Stored instances each get their own target;
/// a kind with no stored instance can still resolve from the environment.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CatalogTarget {
    kind: &'static str,
    namespace: String,
    instance: Option<String>,
}

/// Every stored instance, plus environment-only kinds. In particular, two
/// logins of one provider kind produce two targets rather than collapsing
/// into the profile's active login.
fn catalog_targets(profile: &Profile) -> Vec<CatalogTarget> {
    let mut targets = Vec::new();
    for (name, instance) in profile.instance_entries() {
        match known_kind(&instance.provider) {
            Ok(kind) => targets.push(CatalogTarget {
                kind,
                namespace: normalize_instance_name(name),
                instance: Some(name.to_owned()),
            }),
            Err(err) => eprintln!("rhema-acp: warning: instance {name:?} was not listed: {err}"),
        }
    }
    let active = profile.provider_name();
    for info in rhema_config::PROVIDERS {
        let kind = info.name;
        // A local server is an address to point at, not a login: with no
        // stored instance it is listed only when the profile runs it, or
        // the local kinds would probe the same default port and double
        // every model.
        if !info.login && active.as_deref().is_none_or(|active| active != kind) {
            continue;
        }
        if profile.instance_for_provider(kind).is_none() {
            targets.push(CatalogTarget {
                kind,
                namespace: kind.to_owned(),
                instance: None,
            });
        }
    }
    targets
}

/// Every resolvable instance's catalog, fetched concurrently and sorted by
/// provider, instance namespace, then model id. A target without credentials
/// is absent; a failed fetch warns on stderr and the other rows still land.
pub async fn catalog(
    profile: &Profile,
    llama_url: Option<&str>,
    secrets: Option<&Arc<dyn SecretStore>>,
) -> Vec<CatalogRow> {
    let mut tasks = Vec::new();
    for target in catalog_targets(profile) {
        match catalog_fetch(&target, profile, llama_url, secrets) {
            Ok(Some(task)) => tasks.push((target, task)),
            Ok(None) => {}
            Err(err) => eprintln!(
                "rhema-acp: warning: {}'s catalog was not fetched: {err}",
                target.namespace
            ),
        }
    }
    let mut rows = Vec::new();
    for (target, task) in tasks {
        match task.await {
            Ok(Ok(cards)) => {
                rows.extend(cards.into_iter().map(|card| CatalogRow {
                    provider: target.kind,
                    namespace: target.namespace.clone(),
                    card,
                }));
            }
            Ok(Err(err)) => {
                eprintln!(
                    "rhema-acp: warning: {}'s catalog was not fetched: {err}",
                    target.namespace
                );
            }
            Err(err) => {
                eprintln!(
                    "rhema-acp: warning: {}'s catalog fetch did not finish: {err}",
                    target.namespace
                );
            }
        }
    }
    rows.sort_by(|a, b| {
        a.provider
            .cmp(b.provider)
            .then(a.namespace.cmp(&b.namespace))
            .then(a.card.id.cmp(&b.card.id))
    });
    rows
}

type CatalogTask = tokio::task::JoinHandle<Result<Vec<ModelCard>, ProviderError>>;

/// Spawns one target's catalog fetch; `Ok(None)` when its credentials do not
/// resolve. The listing stays off the turn provider's retry ladder.
fn catalog_fetch(
    target: &CatalogTarget,
    profile: &Profile,
    llama_url: Option<&str>,
    secrets: Option<&Arc<dyn SecretStore>>,
) -> Result<Option<CatalogTask>, String> {
    let instance = target
        .instance
        .as_deref()
        .and_then(|name| profile.instances.get(name));
    let Some(built) = built_for(target.kind, instance, profile, llama_url, secrets)? else {
        return Ok(None);
    };
    Ok(Some(tokio::spawn(async move {
        built.listing.list_models().await
    })))
}

/// Resolves the backend the profile's settings call for. `provider`
/// overrides the stored choice; `model` the stored model; `llama_url`
/// the stored local server URL (llama.cpp, Strata, or QEngine). The stored choice reads through
/// [`Profile::provider_name`], so `RHEMA_PROVIDER` wins over the stored
/// `provider`, the same env-wins convention the keys follow. `Ok(None)`
/// when the chosen kind has no usable credentials, `auth_required` to
/// the client. An `Err` names the configuration problem: nothing
/// configured at all, or a spelling that names no known kind.
pub fn resolve(
    profile: &Profile,
    provider: Option<&str>,
    model: Option<&str>,
    llama_url: Option<&str>,
    secrets: Option<&Arc<dyn SecretStore>>,
) -> Result<Option<Resolved>, String> {
    let stored = profile.provider_name();
    let chosen = provider
        .map(str::to_owned)
        .or(stored)
        .ok_or_else(|| NO_PROVIDER_CONFIGURED.to_owned())?;
    let kind = known_kind(&chosen)?;
    let namespace = model_namespace(
        profile.instance_for_provider(kind).map(|(name, _)| name),
        kind,
    );
    let model = model
        .map(str::to_owned)
        .or_else(|| profile.model.clone())
        // The registry owns the fallback: one table, every frontend.
        .unwrap_or_else(|| rhema_config::default_model(kind).to_owned());
    let provider = provider_for(kind, profile, llama_url, secrets)?;
    Ok(provider.map(|provider| Resolved {
        kind,
        namespace,
        provider,
        model,
    }))
}

/// The fix list a resolution with nothing configured reports. The
/// spelled-out fixes are the point: nothing defaults, so the error is
/// the only guidance a headless or editor-side session gets.
const NO_PROVIDER_CONFIGURED: &str = "no provider configured: set RHEMA_PROVIDER, log in with the rhema TUI, \
     or store one in a profile";

/// Wraps one raw adapter in the retry policy every ACP turn shares.
fn retrying(built: Built) -> Arc<dyn ModelProvider> {
    Arc::new(rhema_provider::Retrying::new(built.provider))
}

/// The protected local entry a refreshed ChatGPT credential writes back to:
/// the instance's `secret_ref`, beside the rest of its key. Without it a
/// rotating refresh token is consumed but never saved, so the next refresh
/// fails with `invalid_grant`.
struct StoredChatGptCredential {
    store: Arc<dyn SecretStore>,
    secret_ref: String,
}

#[async_trait::async_trait]
impl ChatGptCredentialStore for StoredChatGptCredential {
    async fn load(&self) -> Result<Option<String>, String> {
        self.store
            .get(&self.secret_ref)
            .map_err(|err| err.to_string())
    }

    async fn save(&self, credential: String) -> Result<(), String> {
        self.store
            .set(&self.secret_ref, &credential)
            .map_err(|err| err.to_string())
    }

    async fn lock_refresh(&self) -> Result<Box<dyn Send>, String> {
        let store = Arc::clone(&self.store);
        tokio::task::spawn_blocking(move || store.lock_credentials())
            .await
            .map_err(|err| format!("the credential lock task failed: {err}"))?
            .map_err(|err| err.to_string())
    }
}

fn chatgpt_store(
    instance: Option<&ProviderInstance>,
    secrets: Option<&Arc<dyn SecretStore>>,
) -> Option<Arc<dyn ChatGptCredentialStore>> {
    let store = Arc::clone(secrets?);
    let secret_ref = instance?.secret_ref.clone()?;
    Some(Arc::new(StoredChatGptCredential { store, secret_ref }))
}

/// Builds one kind from a specific stored instance, or from the environment
/// when `instance` is `None`. Endpoint, request shape, upstream routing, and
/// credentials all come from that same instance, so selecting a non-active
/// login cannot silently reuse the active login's settings.
fn built_for(
    kind: &str,
    instance: Option<&ProviderInstance>,
    profile: &Profile,
    llama_url: Option<&str>,
    secrets: Option<&Arc<dyn SecretStore>>,
) -> Result<Option<Built>, String> {
    let kind = known_kind(kind)?;
    let key = match instance {
        Some(instance) => profile.instance_api_key(instance, secrets.map(|s| &**s)),
        None => profile.api_key(kind, secrets.map(|s| &**s)),
    };
    let base_url = instance.and_then(|instance| profile.instance_url(instance));
    let api = instance.and_then(|instance| instance.api.map(rhema_config::ProviderApi::as_str));
    let upstream = (kind == "openrouter")
        .then_some(instance)
        .flatten()
        .and_then(|instance| instance.upstream.as_ref())
        .and_then(rhema_config::UpstreamRouting::provider_object);
    let local_url = llama_url
        .map(str::to_owned)
        .or_else(|| instance.and_then(|instance| profile.instance_url(instance)))
        .unwrap_or_else(|| match kind {
            "strata" => profile.strata_url(),
            "qengine" => profile.qengine_url(),
            _ => profile.llama_cpp_url(),
        });
    let built = match kind {
        "llama-cpp" | "strata" | "qengine" => {
            build(kind, key.as_deref(), Some(&local_url), None, None, None)
        }
        _ => {
            let Some(key) = key.as_deref() else {
                return Ok(None);
            };
            if kind == "chatgpt" {
                Ok(rhema_provider_registry::build_chatgpt(
                    key,
                    chatgpt_store(instance, secrets),
                ))
            } else {
                build(
                    kind,
                    Some(key),
                    None,
                    base_url.as_deref(),
                    api,
                    upstream.as_ref(),
                )
            }
        }
    }
    .map_err(|err| err.to_string())?;
    Ok(Some(built))
}

/// The provider a kind's turns ride on. Its active stored instance wins;
/// without one, the environment supplies the backend. `Ok(None)` means the
/// credentials do not resolve, which the serve layer reports as auth_required.
pub fn provider_for(
    kind: &str,
    profile: &Profile,
    llama_url: Option<&str>,
    secrets: Option<&Arc<dyn SecretStore>>,
) -> Result<Option<Arc<dyn ModelProvider>>, String> {
    let kind = known_kind(kind)?;
    let instance = profile
        .instance_for_provider(kind)
        .map(|(_, instance)| instance);
    Ok(built_for(kind, instance, profile, llama_url, secrets)?.map(retrying))
}

/// The provider one stored instance calls for, by its raw profile name.
/// `None` when the instance is absent, unknown, or has no usable credentials.
pub fn provider_for_instance(
    name: &str,
    profile: &Profile,
    llama_url: Option<&str>,
    secrets: Option<&Arc<dyn SecretStore>>,
) -> Option<Arc<dyn ModelProvider>> {
    let instance = profile.instances.get(name)?;
    built_for(
        &instance.provider,
        Some(instance),
        profile,
        llama_url,
        secrets,
    )
    .ok()
    .flatten()
    .map(retrying)
}

/// Resolves the namespace in a model select value. A normalized instance
/// name selects that exact login. A provider kind remains accepted for older
/// clients and canonicalizes to the kind's active instance when one exists.
pub fn resolve_qualified(
    namespace: &str,
    model: String,
    profile: &Profile,
    llama_url: Option<&str>,
    secrets: Option<&Arc<dyn SecretStore>>,
) -> Result<Option<Resolved>, String> {
    let mut matches = profile
        .instance_entries()
        .into_iter()
        .filter(|(name, _)| normalize_instance_name(name) == namespace);
    let first = matches.next();
    if matches.next().is_some() {
        return Err(format!(
            "provider instance namespace \"{namespace}\" is ambiguous; rename one of the instances"
        ));
    }
    if let Some((name, instance)) = first {
        let kind = known_kind(&instance.provider)
            .map_err(|err| format!("provider instance {name:?}: {err}"))?;
        let provider = built_for(kind, Some(instance), profile, llama_url, secrets)?.map(retrying);
        return Ok(provider.map(|provider| Resolved {
            kind,
            namespace: normalize_instance_name(name),
            provider,
            model,
        }));
    }

    let kind = known_kind(namespace).map_err(|_| {
        format!("unknown provider instance or kind \"{namespace}\" in model choice")
    })?;
    let canonical = model_namespace(
        profile.instance_for_provider(kind).map(|(name, _)| name),
        kind,
    );
    let provider = provider_for(kind, profile, llama_url, secrets)?;
    Ok(provider.map(|provider| Resolved {
        kind,
        namespace: canonical,
        provider,
        model,
    }))
}

/// Splits a model select value into an optional replacement namespace and
/// the model id. The first slash separates the namespace; later slashes stay
/// in the model id. A bare value or the current namespace keeps the session's
/// provider. Namespace validation happens in [`resolve_qualified`].
pub fn split_switch<'a>(
    value: &'a str,
    current_namespace: &str,
) -> Result<(Option<&'a str>, String), String> {
    let Some((head, model)) = value.split_once('/') else {
        return Ok((None, value.to_owned()));
    };
    if head.is_empty() || model.is_empty() {
        return Err(format!(
            "invalid model choice \"{value}\"; expected namespace/model"
        ));
    }
    if head == current_namespace {
        return Ok((None, model.to_owned()));
    }
    Ok((Some(head), model.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rhema_config::ProviderInstance;

    fn profile(provider: Option<&str>, model: Option<&str>) -> Profile {
        Profile {
            provider: provider.map(str::to_owned),
            model: model.map(str::to_owned),
            ..Profile::default()
        }
    }

    #[test]
    fn the_keyless_backend_always_resolves() {
        let resolved = resolve(&profile(Some("llama-cpp"), None), None, None, None, None)
            .expect("llama-cpp is keyless and always resolves")
            .expect("llama-cpp is keyless and always resolves");
        assert_eq!(resolved.model, "local");
        let strata = resolve(&profile(Some("strata"), None), None, None, None, None)
            .expect("strata is keyless and always resolves")
            .expect("strata is keyless and always resolves");
        assert_eq!(strata.kind, "strata");
        assert_eq!(strata.model, "strata");
        let qengine = resolve(&profile(Some("qengine"), None), None, None, None, None)
            .expect("qengine is keyless and always resolves")
            .expect("qengine is keyless and always resolves");
        assert_eq!(qengine.kind, "qengine");
        assert_eq!(qengine.model, "qengine");
    }

    #[test]
    fn inactive_local_servers_have_no_environment_only_catalog_target() {
        let mut profile = profile(Some("anthropic"), None);
        profile.upsert_instance(
            "anthropic",
            ProviderInstance {
                provider: "anthropic".into(),
                api_key: Some("k".into()),
                ..ProviderInstance::default()
            },
        );
        let kinds: Vec<&str> = catalog_targets(&profile)
            .iter()
            .map(|target| target.kind)
            .collect();
        assert!(!kinds.contains(&"llama-cpp"), "{kinds:?}");
        assert!(!kinds.contains(&"strata"), "{kinds:?}");
        assert!(!kinds.contains(&"qengine"), "{kinds:?}");

        profile.provider = Some("strata".into());
        let kinds: Vec<&str> = catalog_targets(&profile)
            .iter()
            .map(|target| target.kind)
            .collect();
        assert!(kinds.contains(&"strata"), "{kinds:?}");
        assert!(!kinds.contains(&"llama-cpp"), "{kinds:?}");
        assert!(!kinds.contains(&"qengine"), "{kinds:?}");

        profile.provider = Some("qengine".into());
        let kinds: Vec<&str> = catalog_targets(&profile)
            .iter()
            .map(|target| target.kind)
            .collect();
        assert!(kinds.contains(&"qengine"), "{kinds:?}");
        assert!(!kinds.contains(&"llama-cpp"), "{kinds:?}");
        assert!(!kinds.contains(&"strata"), "{kinds:?}");
    }

    #[test]
    fn the_flags_override_the_stored_choices() {
        let resolved = resolve(
            &profile(Some("openrouter"), Some("custom-model")),
            Some("llama-cpp"),
            Some("flag-model"),
            Some("http://localhost:9999"),
            None,
        )
        .expect("llama-cpp is keyless and always resolves")
        .expect("llama-cpp is keyless and always resolves");
        assert_eq!(resolved.model, "flag-model");
    }

    #[test]
    fn the_model_falls_back_config_then_kind_default() {
        let stored = resolve(
            &profile(Some("llama-cpp"), Some("stored-model")),
            None,
            None,
            None,
            None,
        )
        .expect("llama-cpp is keyless and always resolves")
        .expect("llama-cpp is keyless and always resolves");
        assert_eq!(stored.model, "stored-model");
    }

    #[test]
    fn an_explicit_choice_to_a_keyed_kind_can_only_fail() {
        // Without a resolvable key an explicit openrouter choice is
        // `Ok(None)`, the serve layer answers `auth_required`. A key in
        // the sandbox env would flip this; CI keeps the env bare.
        if std::env::var_os("OPENROUTER_API_KEY").is_some() {
            return;
        }
        assert!(matches!(
            resolve(&profile(None, None), Some("openrouter"), None, None, None),
            Ok(None)
        ));
    }

    #[test]
    fn nothing_configured_is_an_error_naming_the_fixes() {
        // No flag, no stored provider: an error listing the fixes, not a
        // silent google. (An exported RHEMA_PROVIDER in the suite's env
        // would count as configured; CI keeps the env bare.)
        if std::env::var_os("RHEMA_PROVIDER").is_some() {
            return;
        }
        let err = match resolve(&profile(None, None), None, None, None, None) {
            Ok(_) => panic!("nothing is configured, yet a backend resolved"),
            Err(err) => err,
        };
        assert!(
            err.contains("RHEMA_PROVIDER"),
            "the error names the fixes: {err}"
        );
    }

    #[test]
    fn an_unknown_stored_spelling_is_an_error_naming_the_value() {
        if std::env::var_os("RHEMA_PROVIDER").is_some() {
            return;
        }
        let err = match resolve(&profile(Some("nonsense"), None), None, None, None, None) {
            Ok(_) => panic!("an unknown spelling resolved a backend"),
            Err(err) => err,
        };
        assert!(err.contains("nonsense"), "the error names the value: {err}");
        // An explicit unknown kind errors the same way.
        let err = match resolve(&profile(None, None), Some("bogus"), None, None, None) {
            Ok(_) => panic!("an unknown flagged kind resolved a backend"),
            Err(err) => err,
        };
        assert!(err.contains("bogus"), "the error names the value: {err}");
    }

    #[test]
    fn the_copilot_kind_resolves_from_a_stored_token() {
        let mut profile = Profile {
            provider: Some("copilot".into()),
            ..Profile::default()
        };
        profile.upsert_instance(
            "copilot",
            ProviderInstance {
                provider: "copilot".into(),
                api_key: Some("gho_token".into()),
                secret_ref: None,
                base_url: None,
                api: None,
                upstream: None,
            },
        );
        let resolved = resolve(&profile, None, None, None, None)
            .expect("a stored token resolves")
            .expect("a stored token resolves");
        assert_eq!(resolved.kind, "copilot");
        assert_eq!(resolved.model, "gpt-4.1");
    }

    #[test]
    fn the_zai_kind_resolves_from_a_stored_key_and_its_route() {
        let mut profile = Profile {
            provider: Some("zai".into()),
            ..Profile::default()
        };
        profile.upsert_instance(
            "zai",
            ProviderInstance {
                provider: "zai".into(),
                api_key: Some("zkey".into()),
                secret_ref: None,
                base_url: Some("https://proxy.example/api/anthropic".into()),
                api: None,
                upstream: None,
            },
        );
        let resolved = resolve(&profile, None, None, None, None)
            .expect("a stored key resolves")
            .expect("a stored key resolves");
        assert_eq!(resolved.kind, "zai");
        // The kind's own fallback model, not the anthropic one.
        assert_eq!(resolved.model, "GLM-5.3");
        // No key, no provider, `auth_required` to the client.
        let mut keyless = Profile {
            provider: Some("zai".into()),
            ..Profile::default()
        };
        keyless.upsert_instance(
            "zai",
            ProviderInstance {
                provider: "zai".into(),
                api_key: None,
                secret_ref: None,
                base_url: None,
                api: None,
                upstream: None,
            },
        );
        assert!(
            provider_for("zai", &keyless, None, None)
                .expect("a known kind resolves")
                .is_none(),
            "a keyless zai kind is auth_required, not an error"
        );
    }

    #[test]
    fn the_active_instance_supplies_the_startup_namespace() {
        let mut profile = Profile {
            provider: Some("opencode".into()),
            instance: Some("OpenCode Go".into()),
            ..Profile::default()
        };
        profile.upsert_instance(
            "OpenCode Go",
            ProviderInstance {
                provider: "opencode".into(),
                api_key: Some("ockey".into()),
                secret_ref: None,
                base_url: Some("https://opencode.ai/inference/go/openai/v1".into()),
                api: None,
                upstream: None,
            },
        );
        let resolved = resolve(&profile, None, None, None, None)
            .expect("a stored key resolves")
            .expect("the active instance resolves");
        assert_eq!(resolved.kind, "opencode");
        assert_eq!(resolved.namespace, "opencode-go");
    }

    #[test]
    fn instance_namespaces_select_each_login_and_kind_values_stay_compatible() {
        let mut profile = Profile {
            provider: Some("zai".into()),
            instance: Some("GLM Coding Plan".into()),
            ..Profile::default()
        };
        for name in ["GLM Coding Plan", "Zai Backup"] {
            profile.upsert_instance(
                name,
                ProviderInstance {
                    provider: "zai".into(),
                    api_key: Some("zkey".into()),
                    secret_ref: None,
                    base_url: None,
                    api: None,
                    upstream: None,
                },
            );
        }

        let selected = resolve_qualified(
            "zai-backup",
            "glm-5.3-flash".to_owned(),
            &profile,
            None,
            None,
        )
        .expect("a named instance resolves")
        .expect("the stored key resolves");
        assert_eq!(selected.kind, "zai");
        assert_eq!(selected.namespace, "zai-backup");
        assert_eq!(selected.model, "glm-5.3-flash");

        let legacy = resolve_qualified("zai", "glm-5.3-flash".to_owned(), &profile, None, None)
            .expect("a kind fallback resolves")
            .expect("the active instance's key resolves");
        assert_eq!(legacy.namespace, "glm-coding-plan");

        let targets = catalog_targets(&profile);
        let instances: Vec<&str> = targets
            .iter()
            .filter(|target| target.instance.is_some())
            .map(|target| target.namespace.as_str())
            .collect();
        assert_eq!(instances, ["glm-coding-plan", "zai-backup"]);
        assert!(
            targets
                .iter()
                .all(|target| target.kind != "zai" || target.instance.is_some()),
            "a kind with stored instances has no duplicate environment row"
        );
    }

    #[test]
    fn colliding_normalized_instance_names_are_an_error() {
        let mut profile = Profile::default();
        for name in ["Local One", "local-one"] {
            profile.upsert_instance(
                name,
                ProviderInstance {
                    provider: "llama-cpp".into(),
                    ..ProviderInstance::default()
                },
            );
        }
        let err = resolve_qualified("local-one", "local".to_owned(), &profile, None, None)
            .err()
            .expect("two raw names share one namespace");
        assert!(err.contains("ambiguous"), "{err}");
    }

    #[test]
    fn a_provider_for_an_unknown_kind_is_an_error_not_google() {
        let mut keyed = Profile::default();
        keyed.upsert_instance(
            "google",
            ProviderInstance {
                provider: "google".into(),
                api_key: Some("g".into()),
                secret_ref: None,
                base_url: None,
                api: None,
                upstream: None,
            },
        );
        let err = match provider_for("nonsense", &keyed, None, None) {
            Ok(_) => panic!("an unknown kind built a provider"),
            Err(err) => err,
        };
        assert!(err.contains("nonsense"), "the error names the kind: {err}");
    }

    #[test]
    fn a_namespaced_choice_keeps_the_slashed_model_id() {
        let (namespace, model) =
            split_switch("openrouter/z-ai/glm-5.3", "llama-cpp").expect("a namespace switch");
        assert_eq!(namespace, Some("openrouter"));
        assert_eq!(model, "z-ai/glm-5.3");
    }

    #[test]
    fn a_bare_choice_stays_on_the_current_instance() {
        let (namespace, model) = split_switch("mirai-s-27b", "llama-cpp").expect("a bare choice");
        assert_eq!(namespace, None);
        assert_eq!(model, "mirai-s-27b");
    }

    #[test]
    fn the_current_namespace_prefix_is_taken_off_without_a_rebuild() {
        let (namespace, model) = split_switch("mock/other-model", "mock").expect("a mock choice");
        assert_eq!(namespace, None);
        assert_eq!(model, "other-model");

        let (namespace, model) = split_switch("glm-coding-plan/vendor/model", "glm-coding-plan")
            .expect("an instance choice");
        assert_eq!(namespace, None);
        assert_eq!(model, "vendor/model");
    }

    #[test]
    fn an_unknown_namespace_is_an_error_not_a_model_id() {
        let err = resolve_qualified("bogus", "model".to_owned(), &Profile::default(), None, None)
            .err()
            .expect("an unknown namespace");
        assert!(err.contains("bogus"));
    }

    #[test]
    fn a_prefix_that_merely_starts_with_a_kind_name_is_not_that_kind() {
        let err = resolve_qualified(
            "openrouterish",
            "model".to_owned(),
            &Profile::default(),
            None,
            None,
        )
        .err()
        .expect("a near miss");
        assert!(err.contains("openrouterish"));
    }
}
