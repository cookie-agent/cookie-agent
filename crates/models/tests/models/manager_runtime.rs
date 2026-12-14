#![cfg(unix)]

use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::PermissionsExt as _,
    sync::{Arc, Mutex},
};

use cookie_agent_identity::{
    AuthFieldName, AuthMethodId, CatalogRevision, ModelKey, ProviderId, ProviderModelId,
    ProviderSetupRecipeId, RecipeCompilerVersion, SetupFieldId,
};
use cookie_agent_models::{
    BoundedSetupString, HeaderName, ProviderDefinition, SafeSetupValue, SafeStaticHeaderValue,
    adapters::OvenAdapterFamily,
    catalog::{
        CatalogAgeState, CatalogAvailability, CatalogLimits, CatalogModalities, CatalogModelCost,
        CatalogModelEntry, CatalogModelRecord, CatalogModelStatus, CatalogProviderEntry,
        CatalogProviderRecord, CatalogReasoningOption, CatalogRuntimeState, CatalogSnapshot,
        CatalogSource, CatalogTransport, CatalogTransportFuture, CatalogTransportResponse,
        PicoUsdPerMillion,
    },
    manager::{
        EffectiveCredentialSource, ModelManager, ModelManagerError, ProviderConnectRequest,
        ProviderDisconnectRequest, RetainedFamilyMatch, retained_family_match,
    },
    manifests::{
        FrozenProviderSource, ModelSnapshotManifestV1, NormalizedDecimal, build_manifest,
        frozen_binding,
    },
    provider_store::{
        ClientConnectId, ClientRequestId, ConnectMutation, ConnectProposal, ProviderAuthValues,
        ProviderStore, SafePolicyString,
    },
};
use jiff::Timestamp;
use sha2::{Digest as _, Sha256};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

fn revision(label: &str) -> CatalogRevision {
    CatalogRevision::new(format!("sha256:{:x}", Sha256::digest(label.as_bytes()))).unwrap()
}

fn catalog() -> Arc<CatalogSnapshot> {
    let provider_id = ProviderId::new("openai").unwrap();
    let model_id = ProviderModelId::new("gpt-5-mini").unwrap();
    let model = CatalogModelRecord {
        id: model_id.clone(),
        name: "GPT-5 mini".to_owned(),
        description: "test".to_owned(),
        family: None,
        attachment: false,
        reasoning: false,
        tool_call: true,
        structured_output: Some(true),
        temperature: Some(true),
        open_weights: false,
        status: CatalogModelStatus::Stable,
        release_date: "2026-01-01".to_owned(),
        last_updated: "2026-01-01".to_owned(),
        modalities: CatalogModalities {
            input: vec!["text".to_owned()],
            output: vec!["text".to_owned()],
        },
        limits: CatalogLimits {
            context: 128_000,
            input: None,
            output: 16_384,
        },
        shape: None,
        provider: None,
        reasoning_options: Vec::new(),
        cost: None,
        interleaved: None,
        canonical_provenance: None,
        dynamically_loaded_tools: None,
    };
    let record = CatalogProviderRecord {
        id: provider_id.clone(),
        name: "OpenAI".to_owned(),
        environment: vec!["OPENAI_API_KEY".to_owned()],
        npm: "@ai-sdk/openai".to_owned(),
        api: None,
        shape: None,
        documentation_url: "https://example.test/openai".to_owned(),
        models: BTreeMap::from([(
            model_id.clone(),
            CatalogModelEntry {
                id: model_id,
                record: Some(model),
                quarantine: None,
            },
        )]),
    };
    let now = Timestamp::now();
    Arc::new(CatalogSnapshot {
        revision: revision("catalog"),
        source: CatalogSource::Network,
        state: CatalogRuntimeState {
            availability: CatalogAvailability::Ready,
            age: CatalogAgeState::Current,
            last_error: None,
        },
        validated_at: now,
        last_checked_at: now,
        etag: None,
        providers: Arc::new(BTreeMap::from([(
            provider_id.clone(),
            CatalogProviderEntry {
                id: provider_id,
                record: Some(record),
                quarantine: None,
            },
        )])),
        canonical_models: Arc::new(BTreeMap::new()),
        quarantine: Arc::new(Vec::new()),
    })
}

#[test]
fn azure_executables_resolve_native_and_reasoning_replay_per_endpoint() {
    let config = |adaptor: &str,
                  revision: bool,
                  replay: &str,
                  variants: &str|
     -> ProviderDefinition {
        toml::from_str(&format!(r#"
source = "custom"
endpoint = "http://127.0.0.1:9"
adaptor = "{adaptor}"
setup = {{ deployment = "deployment", api_version = "2025-03-01"{revision} }}
auth = {{ method = "azure-api-key-v1", values = {{ api_key = "test-key" }} }}
[models.test]
display_name = "Azure Test"
capabilities = {{ input = ["text"], output = ["text"], context_tokens = 32768, output_tokens = 4096, reasoning = true, temperature = false, top_p = false, seed = false, media = {{}}{replay} }}
{variants}
"#, revision = if revision { ", model = \"gpt-test\", version = \"2026-01-01\", deployment_type = \"GlobalStandard\"" } else { "" })).unwrap()
    };
    for revision in [false, true] {
        for replay in [
            "",
            ", native_replay = \"unsupported\"",
            ", native_replay = \"optional\"",
            ", native_replay = \"required\"",
        ] {
            let temporary = TempDir::new().unwrap();
            let result = ModelManager::new(
                BTreeMap::from([(
                    ProviderId::new("test.azure").unwrap(),
                    config("azure-openai-chat", revision, replay, ""),
                )]),
                empty_catalog(),
                store(&temporary),
            );
            let manager = result.unwrap();
            let resolved = manager
                .current()
                .resolve(&cookie_agent_identity::ModelSelection {
                    model: "test.azure/test".parse().unwrap(),
                    variant: None,
                })
                .unwrap();
            let declaration = &resolved.model().capabilities().replay;
            assert_eq!(
                resolved.model().descriptor().identity.model_id.as_str(),
                "deployment"
            );
            assert!(!declaration.reasoning);
            assert_eq!(
                declaration.capability,
                if replay.contains("unsupported") {
                    oven_sdk::ReplayCapability::Unsupported
                } else if replay.contains("required") {
                    oven_sdk::ReplayCapability::Required
                } else {
                    oven_sdk::ReplayCapability::Optional
                }
            );
        }
    }
    for adaptor in ["azure-openai-chat", "azure-openai-responses"] {
        let temporary = TempDir::new().unwrap();
        let definition = config(
            adaptor,
            true,
            "",
            r#"
model_id = "configured-deployment"
variants = { chat = { model_id = "variant-deployment", adaptor_options = { request_endpoint = "completions" } }, responses = { adaptor_options = { request_endpoint = "responses" } } }
"#,
        );
        let manager = ModelManager::new(
            BTreeMap::from([(ProviderId::new("test.azure").unwrap(), definition)]),
            empty_catalog(),
            store(&temporary),
        )
        .unwrap();
        for (variant, reasoning) in [
            (None, adaptor == "azure-openai-responses"),
            (Some("chat"), false),
            (Some("responses"), true),
        ] {
            let resolved = manager
                .current()
                .resolve(&cookie_agent_identity::ModelSelection {
                    model: "test.azure/test".parse().unwrap(),
                    variant: variant.map(|id| cookie_agent_identity::VariantId::new(id).unwrap()),
                })
                .unwrap();
            assert_eq!(
                resolved.model().capabilities().replay.capability,
                oven_sdk::ReplayCapability::Optional
            );
            assert_eq!(resolved.model().capabilities().replay.reasoning, reasoning);
            assert_eq!(
                resolved.model().descriptor().identity.model_id.as_str(),
                if variant == Some("chat") {
                    "variant-deployment"
                } else {
                    "configured-deployment"
                }
            );
        }
    }
}

#[tokio::test]
async fn configured_wire_model_id_reaches_each_integrated_request_mapping() {
    for (adaptor, setup, auth, suffix) in [
        (
            "openai-chat",
            "{}",
            "{ method = \"bearer-api-key-v1\", values = { api_key = \"test-key\" } }",
            "/v1",
        ),
        (
            "openai-responses",
            "{}",
            "{ method = \"bearer-api-key-v1\", values = { api_key = \"test-key\" } }",
            "/v1",
        ),
        (
            "openai-compatible",
            "{}",
            "{ method = \"no-auth-v1\", values = {} }",
            "/v1",
        ),
        (
            "anthropic",
            "{}",
            "{ method = \"anthropic-api-key-v1\", values = { api_key = \"test-key\" } }",
            "/v1",
        ),
        (
            "anthropic-compatible",
            "{}",
            "{ method = \"anthropic-api-key-v1\", values = { api_key = \"test-key\" } }",
            "/v1",
        ),
        (
            "google-gemini",
            "{}",
            "{ method = \"google-api-key-header-v1\", values = { api_key = \"test-key\" } }",
            "/v1beta",
        ),
        (
            "google-vertex-gemini",
            "{ project = \"project\", location = \"us-central1\" }",
            "{ method = \"oauth-access-token-v1\", values = { access_token = \"test-token\" } }",
            "/v1",
        ),
        (
            "aws-bedrock-converse",
            "{ region = \"us-east-1\" }",
            "{ method = \"aws-sigv4-credentials-v1\", values = { access_key_id = \"test-key\", secret_access_key = \"test-secret\" } }",
            "",
        ),
        (
            "azure-openai-chat",
            "{ deployment = \"inherited\", api_version = \"2025-03-01\" }",
            "{ method = \"azure-api-key-v1\", values = { api_key = \"test-key\" } }",
            "",
        ),
        (
            "azure-openai-responses",
            "{ deployment = \"inherited\", api_version = \"2025-03-01\" }",
            "{ method = \"azure-api-key-v1\", values = { api_key = \"test-key\" } }",
            "",
        ),
        (
            "cohere-v2-chat",
            "{}",
            "{ method = \"bearer-api-key-v1\", values = { api_key = \"test-key\" } }",
            "/v2",
        ),
    ] {
        let (endpoint, captured) = capture_http_request().await;
        let definition: ProviderDefinition = toml::from_str(&format!(r#"
source = "custom"
endpoint = "{endpoint}{suffix}"
adaptor = "{adaptor}"
setup = {setup}
auth = {auth}
[models.local-alias]
display_name = "Local Alias"
model_id = "backend-v1"
capabilities = {{ input = ["text"], output = ["text"], context_tokens = 8192, output_tokens = 2048, tool_calling = true, parallel_tool_calls = false, structured_output = false, reasoning = false, temperature = false, top_p = false, seed = false, media = {{}} }}
"#)).unwrap();
        let temporary = TempDir::new().unwrap();
        let manager = ModelManager::new(
            BTreeMap::from([(ProviderId::new("wire-test").unwrap(), definition)]),
            empty_catalog(),
            store(&temporary),
        )
        .unwrap_or_else(|error| panic!("{adaptor}: {error:?}"));
        let resolved = manager
            .current()
            .resolve(&cookie_agent_identity::ModelSelection {
                model: "wire-test/local-alias".parse().unwrap(),
                variant: None,
            })
            .unwrap();
        let error = resolved
            .model()
            .stream(
                resolved.prepare_request(oven_sdk::Request::new(vec![])),
                oven_sdk::AbortSignal::default(),
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.diagnostics.http_status,
            Some(500),
            "{adaptor}: {error:?}"
        );
        let wire = captured.await.unwrap();
        if matches!(
            adaptor,
            "google-gemini" | "google-vertex-gemini" | "aws-bedrock-converse"
        ) {
            assert!(
                wire.lines().next().unwrap().contains("backend-v1"),
                "{adaptor}"
            );
        } else {
            let body: serde_json::Value =
                serde_json::from_str(wire.split_once("\r\n\r\n").unwrap().1).unwrap();
            assert_eq!(body["model"], "backend-v1", "{adaptor}");
        }
        assert_eq!(
            resolved.selection().model.model_id().as_str(),
            "local-alias"
        );
    }
}

#[tokio::test]
async fn managed_openai_responses_effort_is_not_serialized_as_mode() {
    let (endpoint, captured) = capture_http_request().await;
    let mut snapshot = (*catalog()).clone();
    let provider = Arc::make_mut(&mut snapshot.providers)
        .values_mut()
        .next()
        .unwrap()
        .record
        .as_mut()
        .unwrap();
    provider.api = Some(format!("{endpoint}/v1"));
    let model = provider
        .models
        .values_mut()
        .next()
        .unwrap()
        .record
        .as_mut()
        .unwrap();
    model.reasoning = true;
    model.temperature = Some(false);
    model.reasoning_options = vec![CatalogReasoningOption::Effort {
        values: vec![Some("medium".into())],
    }];
    let temporary = TempDir::new().unwrap();
    let definition =
        toml::from_str::<ProviderDefinition>("source = \"models_dev\"\napi_key = \"test-key\"\n")
            .unwrap();
    let manager = ModelManager::new(
        BTreeMap::from([(ProviderId::new("openai").unwrap(), definition)]),
        Arc::new(snapshot),
        store(&temporary),
    )
    .unwrap();
    let resolved = manager
        .current()
        .resolve(&cookie_agent_identity::ModelSelection {
            model: "openai/gpt-5-mini".parse().unwrap(),
            variant: Some(cookie_agent_identity::VariantId::new("medium").unwrap()),
        })
        .unwrap();
    let error = resolved
        .model()
        .stream(
            resolved.prepare_request(oven_sdk::Request::new(vec![])),
            oven_sdk::AbortSignal::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.diagnostics.http_status, Some(500));
    let wire = captured.await.unwrap();
    let body: serde_json::Value =
        serde_json::from_str(wire.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(body["reasoning"]["effort"], "medium");
    assert!(body["reasoning"].get("mode").is_none());
}

#[tokio::test]
async fn endpoint_switch_variants_dispatch_to_selected_endpoint() {
    for (base_endpoint, selected_endpoint, expected_path, history_field) in [
        (
            "responses",
            "completions",
            "/v1/chat/completions",
            "messages",
        ),
        ("completions", "responses", "/v1/responses", "input"),
    ] {
        let (endpoint, captured) = capture_http_request().await;
        let mut snapshot = (*catalog()).clone();
        let record = Arc::make_mut(&mut snapshot.providers)
            .values_mut()
            .next()
            .unwrap()
            .record
            .as_mut()
            .unwrap();
        record.api = Some(format!("{endpoint}/v1"));
        record.shape = Some(base_endpoint.into());
        let snapshot = Arc::new(snapshot);
        let temporary = TempDir::new().unwrap();
        let authored = BTreeMap::from([(
            ProviderId::new("openai").unwrap(),
            toml::from_str(&format!(
                r#"
source = "models_dev"
[models."gpt-5-mini"]
model_id = "remote-base"
[models."gpt-5-mini".variants.switched]
model_id = "remote-switched"
generation_options = {{ temperature = 0.25 }}
adaptor_options = {{ request_endpoint = "{selected_endpoint}" }}
"#
            ))
            .unwrap(),
        )]);
        let manager =
            ModelManager::new(authored, Arc::clone(&snapshot), store(&temporary)).unwrap();
        manager
            .connect(
                connect_request("frozen-switch", "test-key", &snapshot),
                |_, _| Ok(()),
            )
            .unwrap();
        let runtime = manager.current();
        let manifest = build_manifest(runtime.manifest_payload().unwrap()).unwrap();
        let blueprint = &manifest.payload.blueprints[0];
        let selection = cookie_agent_identity::ModelSelection {
            model: blueprint.selection.model.clone(),
            variant: Some(cookie_agent_identity::VariantId::new("switched").unwrap()),
        };
        let binding = frozen_binding(manifest.revision.clone(), blueprint, selection).unwrap();
        let resolved = runtime.resolve(&binding.selection).unwrap();
        assert_eq!(
            resolved.adapter_family(),
            if selected_endpoint == "responses" {
                OvenAdapterFamily::OpenaiResponses
            } else {
                OvenAdapterFamily::OpenaiChat
            }
        );
        let request =
            resolved.prepare_request(oven_sdk::Request::new(vec![oven_sdk::HistoryTurn::user(
                oven_sdk::UserMessage::new(vec![oven_sdk::InputPart::Text(
                    oven_sdk::TextPart::new("hello"),
                )]),
            )]));
        let error = resolved
            .model()
            .stream(request, oven_sdk::AbortSignal::default())
            .await
            .unwrap_err();
        assert_eq!(error.diagnostics.http_status, Some(500));
        let wire = captured.await.unwrap();
        let mut request_line = wire.lines().next().unwrap().split_whitespace();
        assert_eq!(request_line.next(), Some("POST"));
        let url =
            url::Url::parse(&format!("http://capture{}", request_line.next().unwrap())).unwrap();
        assert_eq!(url.path(), expected_path);
        let body: serde_json::Value =
            serde_json::from_str(wire.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert!(body[history_field].is_array());
        assert_eq!(body["temperature"], 0.25);
        assert_eq!(body["model"], "remote-switched");
        assert_eq!(binding.selection.model.model_id().as_str(), "gpt-5-mini");
        assert_eq!(
            binding.descriptor.provider_metadata["cookie_agent.wire_model_id"],
            "remote-switched"
        );
    }
}

fn cloud_catalog(
    provider: &str,
    npm: &str,
    environment: &[&str],
    model_id: &str,
    family: Option<&str>,
) -> Arc<CatalogSnapshot> {
    let provider_id = ProviderId::new(provider).unwrap();
    let model_id = ProviderModelId::new(model_id).unwrap();
    let environment = environment
        .iter()
        .map(|value| (*value).to_owned())
        .collect::<Vec<_>>();
    let model = CatalogModelRecord {
        id: model_id.clone(),
        name: model_id.to_string(),
        description: "cloud test".to_owned(),
        family: family.map(str::to_owned),
        attachment: false,
        reasoning: false,
        tool_call: true,
        structured_output: Some(true),
        temperature: Some(true),
        open_weights: false,
        status: CatalogModelStatus::Stable,
        release_date: "2026-01-01".to_owned(),
        last_updated: "2026-01-01".to_owned(),
        modalities: CatalogModalities {
            input: vec!["text".to_owned()],
            output: vec!["text".to_owned()],
        },
        limits: CatalogLimits {
            context: 128_000,
            input: None,
            output: 16_384,
        },
        shape: None,
        provider: None,
        reasoning_options: Vec::new(),
        cost: None,
        interleaved: None,
        canonical_provenance: None,
        dynamically_loaded_tools: None,
    };
    let record = CatalogProviderRecord {
        id: provider_id.clone(),
        name: provider.to_owned(),
        environment: environment.clone(),
        npm: npm.to_owned(),
        api: None,
        shape: None,
        documentation_url: "https://example.test/cloud".to_owned(),
        models: BTreeMap::from([(
            model_id.clone(),
            CatalogModelEntry {
                id: model_id,
                record: Some(model),
                quarantine: None,
            },
        )]),
    };
    let now = Timestamp::now();
    Arc::new(CatalogSnapshot {
        revision: revision(provider),
        source: CatalogSource::Network,
        state: CatalogRuntimeState {
            availability: CatalogAvailability::Ready,
            age: CatalogAgeState::Current,
            last_error: None,
        },
        validated_at: now,
        last_checked_at: now,
        etag: None,
        providers: Arc::new(BTreeMap::from([(
            provider_id.clone(),
            CatalogProviderEntry {
                id: provider_id,
                record: Some(record),
                quarantine: None,
            },
        )])),
        canonical_models: Arc::new(BTreeMap::new()),
        quarantine: Arc::new(Vec::new()),
    })
}

fn setup_values(values: &[(&str, &str)]) -> BTreeMap<SetupFieldId, SafeSetupValue> {
    values
        .iter()
        .map(|(field, value)| {
            (
                SetupFieldId::new(*field).unwrap(),
                SafeSetupValue::String(BoundedSetupString::new(*value).unwrap()),
            )
        })
        .collect()
}

#[test]
fn catalog_cost_reaches_the_compiled_runtime_model() {
    let temporary = TempDir::new().unwrap();
    let mut snapshot = (*catalog()).clone();
    Arc::make_mut(&mut snapshot.providers)
        .get_mut(&ProviderId::new("openai").unwrap())
        .unwrap()
        .record
        .as_mut()
        .unwrap()
        .models
        .get_mut(&ProviderModelId::new("gpt-5-mini").unwrap())
        .unwrap()
        .record
        .as_mut()
        .unwrap()
        .cost = Some(CatalogModelCost {
        input: PicoUsdPerMillion::new(2_000_000_000_000),
        output: PicoUsdPerMillion::new(12_000_000_000_000),
        reasoning: None,
        cache_read: Some(PicoUsdPerMillion::new(200_000_000_000)),
        cache_write: Some(PicoUsdPerMillion::new(2_500_000_000_000)),
        context_over_200k: None,
        tiers: Vec::new(),
    });
    let snapshot = Arc::new(snapshot);
    let manager =
        ModelManager::new(BTreeMap::new(), Arc::clone(&snapshot), store(&temporary)).unwrap();
    manager
        .connect(connect_request("connect", "one", &snapshot), |_, _| Ok(()))
        .unwrap();
    let runtime = manager.current();
    let cost = runtime
        .model(&"openai/gpt-5-mini".parse().unwrap())
        .unwrap()
        .model
        .cost
        .as_ref()
        .unwrap();
    assert_eq!(cost.input.value(), 2_000_000_000_000);
    assert_eq!(cost.output.value(), 12_000_000_000_000);
    assert_eq!(cost.cache_read.unwrap().value(), 200_000_000_000);
    assert_eq!(cost.cache_write.unwrap().value(), 2_500_000_000_000);
}

#[test]
fn authored_custom_provider_shadows_catalog_on_id_collision() {
    let temporary = TempDir::new().unwrap();
    let catalog = cloud_catalog(
        "openai",
        "@ai-sdk/openai",
        &["OPENAI_API_KEY"],
        "gpt-test",
        None,
    );
    // Establish a store-backed managed connection for the catalog provider
    // first, so the collision test also covers stored credentials.
    let managed =
        ModelManager::new(BTreeMap::new(), Arc::clone(&catalog), store(&temporary)).unwrap();
    managed
        .connect(
            ProviderConnectRequest {
                provider_id: ProviderId::new("openai").unwrap(),
                expected_catalog_revision: catalog.revision.clone(),
                setup_values: setup_values(&[]),
                auth_method: AuthMethodId::new("bearer-api-key-v1").unwrap(),
                auth_values: auth_values(&[("api_key", "stored-secret")]),
                client_connect_id: ClientConnectId::new("openai-managed").unwrap(),
            },
            |_, _| Ok(()),
        )
        .unwrap();
    assert!(
        managed
            .current()
            .models()
            .keys()
            .any(|key| key.as_str() == "openai/gpt-test")
    );
    // A bare custom provider ID that collides with a catalog provider takes
    // precedence: only the authored custom models are compiled and the stored
    // managed connection is shadowed.
    let definition = toml::from_str::<ProviderDefinition>(
        r#"source = "custom"
endpoint = "http://127.0.0.1:9/v1"
adaptor = "openai-compatible"
auth = { method = "bearer-api-key-v1", values = { api_key = "test-key" } }

[models.gateway-model]
display_name = "Gateway Model"
capabilities = { input = ["text"], output = ["text"], context_tokens = 32768, output_tokens = 4096, tool_calling = true, parallel_tool_calls = true, structured_output = true, reasoning = false, temperature = true, top_p = true, seed = false, native_replay = "unsupported", media = {} }
"#,
    )
    .unwrap();
    let authored = BTreeMap::from([(ProviderId::new("openai").unwrap(), definition)]);
    let manager = ModelManager::new(authored, catalog, store(&temporary)).unwrap();
    let runtime = manager.current();

    assert!(
        runtime
            .models()
            .keys()
            .any(|key| key.as_str() == "openai/gateway-model")
    );
    assert!(
        !runtime
            .models()
            .keys()
            .any(|key| key.as_str() == "openai/gpt-test")
    );
    assert!(runtime.models().values().all(|model| {
        matches!(
            model.source,
            cookie_agent_models::manager::RuntimeProviderSource::Custom { .. }
        )
    }));
    // The shadowed managed provider contributes no provider state: custom
    // providers are config-only and the stored connection is not exposed.
    assert!(
        !runtime
            .providers()
            .iter()
            .any(|provider| provider.id.as_str() == "openai")
    );
}

#[test]
fn bare_custom_provider_ids_are_supported() {
    let temporary = TempDir::new().unwrap();
    let definition = toml::from_str::<ProviderDefinition>(
        r#"source = "custom"
endpoint = "http://127.0.0.1:9/v1"
adaptor = "openai-compatible"
auth = { method = "bearer-api-key-v1", values = { api_key = "test-key" } }

[models.model-1]
display_name = "Gateway Model"
capabilities = { input = ["text"], output = ["text"], context_tokens = 32768, output_tokens = 4096, tool_calling = true, parallel_tool_calls = true, structured_output = true, reasoning = false, temperature = true, top_p = true, seed = false, native_replay = "unsupported", media = {} }
"#,
    )
    .unwrap();
    let authored = BTreeMap::from([(ProviderId::new("gateway").unwrap(), definition)]);
    let catalog = empty_catalog();
    let manager = ModelManager::new(authored, Arc::clone(&catalog), store(&temporary)).unwrap();
    let runtime = manager.current();
    assert!(
        runtime
            .models()
            .keys()
            .any(|key| key.as_str() == "gateway/model-1")
    );
    // Store-backed connect is rejected for authored custom providers.
    let error = manager
        .connect(
            ProviderConnectRequest {
                provider_id: ProviderId::new("gateway").unwrap(),
                expected_catalog_revision: catalog.revision.clone(),
                setup_values: setup_values(&[]),
                auth_method: AuthMethodId::new("bearer-api-key-v1").unwrap(),
                auth_values: auth_values(&[("api_key", "secret")]),
                client_connect_id: ClientConnectId::new("gateway-connect").unwrap(),
            },
            |_, _| Ok(()),
        )
        .unwrap_err();
    assert!(matches!(
        error,
        ModelManagerError::CustomProviderNotStoreBacked
    ));
}

#[test]
fn stored_alternative_bearer_auth_is_effective_for_anthropic_and_azure() {
    for (provider, npm, environment, setup) in [
        (
            "anthropic",
            "@ai-sdk/anthropic",
            vec!["ANTHROPIC_API_KEY"],
            Vec::new(),
        ),
        (
            "azure",
            "@ai-sdk/azure",
            vec!["AZURE_API_KEY", "AZURE_RESOURCE_NAME"],
            vec![("resource_name", "example")],
        ),
    ] {
        let temporary = TempDir::new().unwrap();
        let catalog = cloud_catalog(provider, npm, &environment, "model-1", None);
        let manager =
            ModelManager::new(BTreeMap::new(), Arc::clone(&catalog), store(&temporary)).unwrap();
        manager
            .connect(
                ProviderConnectRequest {
                    provider_id: ProviderId::new(provider).unwrap(),
                    expected_catalog_revision: catalog.revision.clone(),
                    setup_values: setup_values(&setup),
                    auth_method: AuthMethodId::new("bearer-api-key-v1").unwrap(),
                    auth_values: auth_values(&[("api_key", "secret")]),
                    client_connect_id: ClientConnectId::new(format!("{provider}-bearer")).unwrap(),
                },
                |_, _| Ok(()),
            )
            .unwrap();
        let runtime = manager.current();
        assert_eq!(
            runtime.providers()[0].effective_auth,
            EffectiveCredentialSource::ProviderStore
        );
        assert!(runtime.models().values().all(|model| {
            model.model.status == cookie_agent_models::compiler::CompiledModelStatus::Available
                && model.model.auth.method == "bearer-api-key-v1"
        }));
    }
}

fn auth_values(values: &[(&str, &str)]) -> ProviderAuthValues {
    ProviderAuthValues::new(
        values
            .iter()
            .map(|(field, value)| (AuthFieldName::new(*field).unwrap(), (*value).to_owned()))
            .collect(),
    )
    .unwrap()
}

fn store(temporary: &TempDir) -> ProviderStore {
    fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o700)).unwrap();
    ProviderStore::open(temporary.path().join("providers")).unwrap()
}

#[derive(Clone)]
struct FixtureCatalogTransport {
    body: Arc<Mutex<Option<Vec<u8>>>>,
}

impl CatalogTransport for FixtureCatalogTransport {
    fn fetch(&self, _etag: Option<String>) -> CatalogTransportFuture<'_> {
        let body = self.body.lock().unwrap().take().unwrap();
        Box::pin(async move { Ok(CatalogTransportResponse::from_bytes(200, body)) })
    }
}

async fn fixture_catalog(
    temporary: &TempDir,
    directory: &str,
    body: &[u8],
) -> Arc<CatalogSnapshot> {
    fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let catalog_directory =
        cookie_agent_models::secure_store::SecureDirectory::open_in(temporary.path(), directory)
            .unwrap();
    Arc::new(
        cookie_agent_models::catalog::CatalogManager::new(
            FixtureCatalogTransport {
                body: Arc::new(Mutex::new(Some(body.to_vec()))),
            },
            catalog_directory,
        )
        .refresh_at("2026-08-06T00:00:00Z".parse().unwrap())
        .await
        .unwrap(),
    )
}

#[tokio::test]
async fn kimi_for_coding_catalog_connect_compiles_full_runtime() {
    let temporary = TempDir::new().unwrap();
    let catalog = fixture_catalog(
        &temporary,
        "catalog",
        include_bytes!("../fixtures/models-dev-kimi-for-coding.json"),
    )
    .await;
    let manager =
        ModelManager::new(BTreeMap::new(), Arc::clone(&catalog), store(&temporary)).unwrap();
    let result = manager.connect(
        ProviderConnectRequest {
            provider_id: ProviderId::new("kimi-for-coding").unwrap(),
            expected_catalog_revision: catalog.revision.clone(),
            setup_values: BTreeMap::new(),
            auth_method: AuthMethodId::new("anthropic-api-key-v1").unwrap(),
            auth_values: auth_values(&[("api_key", "dummy")]),
            client_connect_id: ClientConnectId::new("kimi-connect").unwrap(),
        },
        |_, _| Ok(()),
    );
    assert!(result.is_ok(), "{result:?}");
    let runtime = manager.current();
    let kimi_models = runtime
        .models()
        .values()
        .filter(|model| model.key.provider_id().as_str() == "kimi-for-coding")
        .collect::<Vec<_>>();
    assert_eq!(kimi_models.len(), 4, "runtime={runtime:?}");
    assert!(kimi_models.iter().all(|model| {
        model.model.status == cookie_agent_models::compiler::CompiledModelStatus::Available
    }));
    assert!(kimi_models.iter().all(|model| {
        !model.model.capabilities.reasoning
            || model.model.capabilities.native_replay
                == cookie_agent_models::ReplayCapability::Required
    }));
    let k3 = kimi_models
        .iter()
        .find(|model| model.key.model_id().as_str() == "k3")
        .unwrap();
    assert_eq!(
        k3.model
            .variant_order
            .iter()
            .map(|id| id.as_str())
            .collect::<Vec<_>>(),
        ["off", "low", "high", "max"]
    );
    assert!(!k3.model.variants.keys().any(|id| id.as_str() == "on"));
}

#[tokio::test]
async fn nested_provider_manifest_keeps_catalog_endpoint_identity() {
    let temporary = TempDir::new().unwrap();
    let catalog = fixture_catalog(
        &temporary,
        "catalog",
        include_bytes!("../fixtures/models-dev-kimi-for-coding.json"),
    )
    .await;
    let manager =
        ModelManager::new(BTreeMap::new(), Arc::clone(&catalog), store(&temporary)).unwrap();
    manager
        .connect(
            ProviderConnectRequest {
                provider_id: ProviderId::new("kimi-for-coding").unwrap(),
                expected_catalog_revision: catalog.revision.clone(),
                setup_values: BTreeMap::new(),
                auth_method: AuthMethodId::new("anthropic-api-key-v1").unwrap(),
                auth_values: auth_values(&[("api_key", "dummy")]),
                client_connect_id: ClientConnectId::new("kimi-endpoint").unwrap(),
            },
            |_, _| Ok(()),
        )
        .unwrap();
    let runtime = manager.current();
    let connection = runtime
        .store()
        .provider(&ProviderId::new("kimi-for-coding").unwrap())
        .unwrap();
    // The stored endpoint identity is the catalog endpoint, which differs
    // from the anthropic family default endpoint; the manifest must carry it
    // and every model must still resolve.
    assert_eq!(
        connection.policy.default_endpoint_identity.as_str(),
        "https://api.kimi.com/coding/v1"
    );
    let manifest = build_manifest(runtime.manifest_payload().unwrap()).unwrap();
    assert!(!manifest.payload.blueprints.is_empty());
    for blueprint in &manifest.payload.blueprints {
        assert_eq!(
            blueprint.endpoint_identity.as_str(),
            "https://api.kimi.com/coding/v1"
        );
        runtime.resolve(&blueprint.selection).unwrap();
    }
}

#[tokio::test]
async fn nested_provider_store_rejected_when_catalog_endpoint_drifts() {
    let temporary = TempDir::new().unwrap();
    let catalog = fixture_catalog(
        &temporary,
        "catalog",
        include_bytes!("../fixtures/models-dev-kimi-for-coding.json"),
    )
    .await;
    let manager =
        ModelManager::new(BTreeMap::new(), Arc::clone(&catalog), store(&temporary)).unwrap();
    manager
        .connect(
            ProviderConnectRequest {
                provider_id: ProviderId::new("kimi-for-coding").unwrap(),
                expected_catalog_revision: catalog.revision.clone(),
                setup_values: BTreeMap::new(),
                auth_method: AuthMethodId::new("anthropic-api-key-v1").unwrap(),
                auth_values: auth_values(&[("api_key", "dummy")]),
                client_connect_id: ClientConnectId::new("kimi-drift").unwrap(),
            },
            |_, _| Ok(()),
        )
        .unwrap();
    let provider_id = ProviderId::new("kimi-for-coding").unwrap();
    let mut drifted = (*catalog).clone();
    let entry = Arc::make_mut(&mut drifted.providers)
        .get_mut(&provider_id)
        .unwrap();
    entry.record.as_mut().unwrap().api = Some("https://example.invalid/v1".to_owned());
    let manager = ModelManager::new(BTreeMap::new(), Arc::new(drifted), store(&temporary)).unwrap();
    let runtime = manager.current();
    let kimi_models = runtime
        .unavailable_models()
        .values()
        .filter(|model| model.key.provider_id() == provider_id)
        .collect::<Vec<_>>();
    assert_eq!(kimi_models.len(), 4, "runtime={runtime:?}");
    assert!(kimi_models.iter().all(|model| {
        model.status == cookie_agent_models::compiler::CompiledModelStatus::CredentialsUnavailable
    }));
}

#[tokio::test]
async fn anthropic_family_catalog_endpoints_connect_and_compile() {
    for (provider, api) in [
        (
            "thinkingmachines",
            "https://tinker.thinkingmachines.dev/services/tinker-prod/anthropic/api/v1",
        ),
        ("freemodel", "https://cc.freemodel.dev/v1"),
        ("minimax", "https://api.minimax.io/anthropic/v1"),
        ("subconscious", "https://api.subconscious.dev/v1"),
        ("minimax-coding-plan", "https://api.minimax.io/anthropic/v1"),
        ("minimax-cn", "https://api.minimaxi.com/anthropic/v1"),
        (
            "minimax-cn-coding-plan",
            "https://api.minimaxi.com/anthropic/v1",
        ),
    ] {
        let temporary = TempDir::new().unwrap();
        let source = fixture_catalog(
            &temporary,
            "catalog",
            include_bytes!("../fixtures/models-dev-kimi-for-coding.json"),
        )
        .await;
        let source_id = ProviderId::new("kimi-for-coding").unwrap();
        let provider_id = ProviderId::new(provider).unwrap();
        let mut snapshot = (*source).clone();
        let mut entry = Arc::make_mut(&mut snapshot.providers)
            .remove(&source_id)
            .unwrap();
        entry.id = provider_id.clone();
        let record = entry.record.as_mut().unwrap();
        record.id = provider_id.clone();
        record.name = provider.to_owned();
        record.api = Some(api.to_owned());
        let (model_id, model) = record.models.first_key_value().unwrap();
        record.models = BTreeMap::from([(model_id.clone(), model.clone())]);
        snapshot.providers = Arc::new(BTreeMap::from([(provider_id.clone(), entry)]));
        let catalog = Arc::new(snapshot);
        let manager =
            ModelManager::new(BTreeMap::new(), Arc::clone(&catalog), store(&temporary)).unwrap();
        manager
            .connect(
                ProviderConnectRequest {
                    provider_id: provider_id.clone(),
                    expected_catalog_revision: catalog.revision.clone(),
                    setup_values: BTreeMap::new(),
                    auth_method: AuthMethodId::new("anthropic-api-key-v1").unwrap(),
                    auth_values: auth_values(&[("api_key", "dummy")]),
                    client_connect_id: ClientConnectId::new(format!("{provider}-connect")).unwrap(),
                },
                |_, _| Ok(()),
            )
            .unwrap();
        let runtime = manager.current();
        assert_eq!(
            runtime.providers()[0].effective_auth,
            EffectiveCredentialSource::ProviderStore,
            "{provider}"
        );
        assert!(
            runtime.models().values().all(|model| {
                model.model.status == cookie_agent_models::compiler::CompiledModelStatus::Available
            }),
            "{provider}"
        );
    }
}

#[tokio::test]
async fn nested_anthropic_beta_catalog_metadata_compiles_manager_runtime() {
    let temporary = TempDir::new().unwrap();
    let catalog = fixture_catalog(
        &temporary,
        "catalog",
        include_bytes!("../fixtures/models-dev-live-audit-2026-08-05.json"),
    )
    .await;
    let manager = ModelManager::new(BTreeMap::new(), catalog, store(&temporary)).unwrap();
    let runtime = manager.current();
    for provider in [
        "anyapi",
        "snowflake-cortex",
        "github-copilot",
        "auriko",
        "orcarouter",
        "gmicloud",
        "anthropic",
        "databricks",
    ] {
        let provider_id = ProviderId::new(provider).unwrap();
        let state = runtime
            .providers()
            .iter()
            .find(|state| state.id == provider_id)
            .unwrap();
        assert_eq!(state.support_reason, None, "{provider}");
        assert!(
            runtime
                .unavailable_models()
                .keys()
                .any(|model| model.provider_id() == provider_id),
            "{provider}"
        );
    }
}

#[test]
fn runtime_provider_projection_preserves_catalog_drift_code() {
    let temporary = TempDir::new().unwrap();
    let mut snapshot = (*catalog()).clone();
    let provider_id = ProviderId::new("openai").unwrap();
    let record = Arc::make_mut(&mut snapshot.providers)
        .get_mut(&provider_id)
        .unwrap()
        .record
        .as_mut()
        .unwrap();
    record.shape = Some("responses".to_owned());
    let manager =
        ModelManager::new(BTreeMap::new(), Arc::new(snapshot), store(&temporary)).unwrap();
    assert_eq!(manager.current().providers()[0].support_reason, None);
    assert!(
        manager
            .connect(
                connect_request("quarantined", "secret", manager.current().catalog()),
                |_, _| Ok(())
            )
            .is_ok()
    );
}

fn empty_catalog() -> Arc<CatalogSnapshot> {
    let now = Timestamp::now();
    Arc::new(CatalogSnapshot {
        revision: revision("empty-catalog"),
        source: CatalogSource::Bootstrap,
        state: CatalogRuntimeState {
            availability: CatalogAvailability::Bootstrap,
            age: CatalogAgeState::Current,
            last_error: None,
        },
        validated_at: now,
        last_checked_at: now,
        etag: None,
        providers: Arc::new(BTreeMap::new()),
        canonical_models: Arc::new(BTreeMap::new()),
        quarantine: Arc::new(Vec::new()),
    })
}

async fn mock_sse_server(body: String) -> (String, tokio::task::JoinHandle<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut buffer = [0_u8; 8192];
        loop {
            let read = socket.read(&mut buffer).await.unwrap();
            if read == 0 {
                break;
            }
            request.extend_from_slice(&buffer[..read]);
            if request.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }
        let response = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        socket.write_all(response.as_bytes()).await.unwrap();
        String::from_utf8_lossy(&request).into_owned()
    });
    (format!("http://{address}/v1"), task)
}

async fn capture_http_request() -> (String, tokio::task::JoinHandle<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut buffer = [0_u8; 8192];
        let mut expected = None;
        loop {
            let read = socket.read(&mut buffer).await.unwrap();
            if read == 0 {
                break;
            }
            request.extend_from_slice(&buffer[..read]);
            if expected.is_none()
                && let Some(header_end) =
                    request.windows(4).position(|window| window == b"\r\n\r\n")
            {
                let header_end = header_end + 4;
                let headers = String::from_utf8_lossy(&request[..header_end]);
                let content_length = headers
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .and_then(|value| value.trim().parse::<usize>().ok())
                    })
                    .unwrap_or(0);
                expected = Some(header_end + content_length);
            }
            if expected.is_some_and(|expected| request.len() >= expected) {
                break;
            }
        }
        socket
            .write_all(b"HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
            .await
            .unwrap();
        String::from_utf8_lossy(&request).into_owned()
    });
    (format!("http://{address}"), task)
}

fn connect_request(id: &str, secret: &str, catalog: &CatalogSnapshot) -> ProviderConnectRequest {
    ProviderConnectRequest {
        provider_id: ProviderId::new("openai").unwrap(),
        expected_catalog_revision: catalog.revision.clone(),
        setup_values: BTreeMap::new(),
        auth_method: AuthMethodId::new("bearer-api-key-v1").unwrap(),
        auth_values: ProviderAuthValues::new(BTreeMap::from([(
            AuthFieldName::new("api_key").unwrap(),
            secret.to_owned(),
        )]))
        .unwrap(),
        client_connect_id: ClientConnectId::new(id).unwrap(),
    }
}

#[test]
fn failed_connect_and_disconnect_candidates_leave_store_and_runtime_unchanged() {
    let temporary = TempDir::new().unwrap();
    let catalog = catalog();
    let manager =
        ModelManager::new(BTreeMap::new(), Arc::clone(&catalog), store(&temporary)).unwrap();
    let before = manager.current();
    let store_before = manager.current().store().store_revision().clone();
    let error = manager
        .connect(connect_request("connect-fail", "one", &catalog), |_, _| {
            Err::<(), _>(ModelManagerError::RuntimeCompileFailed)
        })
        .unwrap_err();
    assert!(matches!(error, ModelManagerError::RuntimeCompileFailed));
    assert_eq!(
        manager.current().runtime_revision(),
        before.runtime_revision()
    );
    assert_eq!(manager.current().store().store_revision(), &store_before);

    manager
        .connect(
            connect_request("connect-ok", "one", &catalog),
            |_, _| Ok(()),
        )
        .unwrap();
    let connected = manager.current();
    let connection = connected
        .store()
        .provider(&ProviderId::new("openai").unwrap())
        .unwrap();
    let disconnect = ProviderDisconnectRequest {
        provider_id: ProviderId::new("openai").unwrap(),
        expected_runtime_revision: connected.runtime_revision().clone(),
        expected_provider_state_revision: connected.provider_state_revision(),
        expected_connection_generation: Some(connection.connection_generation),
        client_request_id: ClientRequestId::new("disconnect-fail").unwrap(),
    };
    assert!(
        manager
            .disconnect(disconnect, |_, _| {
                Err::<(), _>(ModelManagerError::RuntimeCompileFailed)
            })
            .is_err()
    );
    assert_eq!(
        manager.current().runtime_revision(),
        connected.runtime_revision()
    );
    assert!(
        manager
            .current()
            .store()
            .provider(&ProviderId::new("openai").unwrap())
            .is_some()
    );
}

#[test]
fn same_id_replays_and_secret_rotation_preserves_safe_model_revision_and_snapshots() {
    let temporary = TempDir::new().unwrap();
    let catalog = catalog();
    let manager =
        ModelManager::new(BTreeMap::new(), Arc::clone(&catalog), store(&temporary)).unwrap();
    let first = manager
        .connect(connect_request("same", "one", &catalog), |_, _| {
            Ok("publish")
        })
        .unwrap();
    assert!(!first.replayed);
    assert_eq!(
        first.effective_auth,
        EffectiveCredentialSource::ProviderStore
    );
    let replay = manager
        .connect(
            connect_request("same", "one", &catalog),
            |_, _| -> Result<(), ModelManagerError> {
                panic!("replay must not compile or publish")
            },
        )
        .unwrap();
    assert!(replay.replayed);
    assert!(replay.publication.is_none());

    let safe_revision = manager.current().model_revision().clone();
    let selection = cookie_agent_identity::ModelSelection {
        model: "openai/gpt-5-mini".parse().unwrap(),
        variant: None,
    };
    let old_runtime = manager.current();
    let old_handle = Arc::clone(old_runtime.resolve(&selection).unwrap().model());
    manager
        .connect(connect_request("rotate", "two", &catalog), |_, _| Ok(()))
        .unwrap();
    assert_eq!(manager.current().model_revision(), &safe_revision);
    let new_handle = Arc::clone(manager.current().resolve(&selection).unwrap().model());
    assert!(!Arc::ptr_eq(&old_handle, &new_handle));
    assert!(Arc::ptr_eq(
        &old_handle,
        old_runtime.resolve(&selection).unwrap().model()
    ));
}

/// `catalog()` plus a second OpenAI-family provider, `second`.
fn two_provider_catalog() -> Arc<CatalogSnapshot> {
    let mut snapshot = (*catalog()).clone();
    let providers = Arc::make_mut(&mut snapshot.providers);
    let mut entry = providers[&ProviderId::new("openai").unwrap()].clone();
    let second = ProviderId::new("second").unwrap();
    entry.id = second.clone();
    let record = entry.record.as_mut().unwrap();
    record.id = second.clone();
    record.name = "Second".to_owned();
    providers.insert(second, entry);
    Arc::new(snapshot)
}

#[test]
fn recompiles_reuse_only_providers_whose_inputs_are_unchanged() {
    let temporary = TempDir::new().unwrap();
    let catalog = two_provider_catalog();
    let manager =
        ModelManager::new(BTreeMap::new(), Arc::clone(&catalog), store(&temporary)).unwrap();
    let openai: ModelKey = "openai/gpt-5-mini".parse().unwrap();
    let second: ModelKey = "second/gpt-5-mini".parse().unwrap();
    let before = manager.current();

    // Connecting openai recompiles openai only.
    manager
        .connect(connect_request("connect", "one", &catalog), |_, _| Ok(()))
        .unwrap();
    let connected = manager.current();
    assert!(before.model(&openai).is_none());
    assert!(Arc::ptr_eq(
        &before.unavailable_models()[&second],
        &connected.unavailable_models()[&second]
    ));
    assert_eq!(
        connected.model(&openai).unwrap().model.status,
        cookie_agent_models::compiler::CompiledModelStatus::Available
    );
    assert_eq!(
        connected.model_status(&second),
        Some(cookie_agent_models::compiler::CompiledModelStatus::CredentialsUnavailable)
    );

    // A fresh but equal authored map and catalog snapshot reuse everything.
    let (unchanged, ()) = manager
        .reload_inputs(BTreeMap::new(), two_provider_catalog(), |_| Ok(()))
        .unwrap();
    assert!(Arc::ptr_eq(
        &connected.models()[&openai],
        &unchanged.models()[&openai]
    ));
    assert!(Arc::ptr_eq(
        &connected.unavailable_models()[&second],
        &unchanged.unavailable_models()[&second]
    ));
    assert_eq!(unchanged.model_revision(), connected.model_revision());

    // A changed catalog entry recompiles that provider even under the same
    // revision label.
    let mut renamed = (*two_provider_catalog()).clone();
    let entry = Arc::make_mut(&mut renamed.providers)
        .get_mut(&ProviderId::new("second").unwrap())
        .unwrap();
    entry
        .record
        .as_mut()
        .unwrap()
        .models
        .values_mut()
        .next()
        .unwrap()
        .record
        .as_mut()
        .unwrap()
        .name = "Renamed".to_owned();
    let (renamed, ()) = manager
        .reload_inputs(BTreeMap::new(), Arc::new(renamed), |_| Ok(()))
        .unwrap();
    assert!(Arc::ptr_eq(
        &unchanged.models()[&openai],
        &renamed.models()[&openai]
    ));
    assert!(!Arc::ptr_eq(
        &unchanged.unavailable_models()[&second],
        &renamed.unavailable_models()[&second]
    ));
    assert_eq!(
        renamed.unavailable_models()[&second].display_name,
        "Renamed"
    );
}

#[test]
fn retained_family_match_rejects_each_persisted_policy_field_drift() {
    let temporary = TempDir::new().unwrap();
    let catalog = catalog();
    let manager =
        ModelManager::new(BTreeMap::new(), Arc::clone(&catalog), store(&temporary)).unwrap();
    manager
        .connect(
            connect_request("retained-policy", "one", &catalog),
            |_, _| Ok(()),
        )
        .unwrap();
    let provider_id = ProviderId::new("openai").unwrap();
    let connection = manager
        .current()
        .store()
        .provider(&provider_id)
        .unwrap()
        .clone();
    assert_eq!(
        retained_family_match(&provider_id, &connection),
        RetainedFamilyMatch::SupportedRemoved
    );

    let rejected = |connection| {
        assert_eq!(
            retained_family_match(&provider_id, &connection),
            RetainedFamilyMatch::RemovedWithoutRetainedFamilyMatch
        );
    };
    let mut drift = connection.clone();
    drift.provider_id = ProviderId::new("anthropic").unwrap();
    rejected(drift);
    let mut drift = connection.clone();
    drift.policy.family_id = SafePolicyString::new("openai-chat").unwrap();
    rejected(drift);
    let mut drift = connection.clone();
    drift.policy.adapter_id = SafePolicyString::new("oven.openai.chat").unwrap();
    assert_eq!(
        drift.policy.source_record_digest,
        connection.policy.source_record_digest
    );
    rejected(drift);
    let mut drift = connection.clone();
    drift.policy.setup_recipe = ProviderSetupRecipeId::new("vertex-setup-v1").unwrap();
    rejected(drift);
    let mut drift = connection.clone();
    drift.policy.compiler_version =
        RecipeCompilerVersion::new("family-registry-compiler-v2").unwrap();
    rejected(drift);
    let mut drift = connection.clone();
    drift.auth_method = AuthMethodId::new("no-auth-v1").unwrap();
    rejected(drift);
    // Endpoint identity drift is intentionally not rejected here: the
    // catalog-less retained-family check cannot resolve the current catalog
    // endpoint, so endpoint enforcement lives in the catalog-aware compile
    // path (see nested_provider_store_rejected_when_catalog_endpoint_drifts).
    let mut drift = connection.clone();
    drift.policy.package_claim = SafePolicyString::new("@ai-sdk/openai-forged").unwrap();
    rejected(drift);
    let mut drift = connection.clone();
    drift.policy.recipe_fingerprint =
        cookie_agent_models::Sha256Digest::new("a".repeat(64)).unwrap();
    assert_eq!(
        drift.policy.source_record_digest,
        connection.policy.source_record_digest
    );
    rejected(drift);
    let mut drift = connection.clone();
    drift.setup_values.insert(
        SetupFieldId::new("region").unwrap(),
        SafeSetupValue::String(BoundedSetupString::new("us-east-1").unwrap()),
    );
    rejected(drift);
    let mut drift = connection;
    drift.setup_fingerprint = cookie_agent_models::Sha256Digest::new("b".repeat(64)).unwrap();
    rejected(drift);
}

#[test]
fn source_record_digest_tracks_exact_catalog_record_independently_of_recipe_identity() {
    let first_temporary = TempDir::new().unwrap();
    let first_catalog = catalog();
    let first = ModelManager::new(
        BTreeMap::new(),
        Arc::clone(&first_catalog),
        store(&first_temporary),
    )
    .unwrap();
    first
        .connect(
            connect_request("source-digest", "secret", &first_catalog),
            |_, _| Ok(()),
        )
        .unwrap();
    let provider_id = ProviderId::new("openai").unwrap();
    let first_connection = first
        .current()
        .store()
        .provider(&provider_id)
        .unwrap()
        .clone();
    let first_source = first_connection.policy.source_record_digest.clone();

    let mut changed_catalog = (*first_catalog).clone();
    Arc::make_mut(&mut changed_catalog.providers)
        .get_mut(&provider_id)
        .unwrap()
        .record
        .as_mut()
        .unwrap()
        .documentation_url = "https://example.test/changed-provenance".to_owned();
    let second_temporary = TempDir::new().unwrap();
    let changed_catalog = Arc::new(changed_catalog);
    let second = ModelManager::new(
        BTreeMap::new(),
        Arc::clone(&changed_catalog),
        store(&second_temporary),
    )
    .unwrap();
    second
        .connect(
            connect_request("source-digest", "secret", &changed_catalog),
            |_, _| Ok(()),
        )
        .unwrap();
    let (second_source, second_recipe) =
        match &second.current().models().values().next().unwrap().source {
            cookie_agent_models::manager::RuntimeProviderSource::Managed {
                source_record_digest,
                recipe_fingerprint,
                ..
            } => (source_record_digest.clone(), recipe_fingerprint.clone()),
            cookie_agent_models::manager::RuntimeProviderSource::Custom { .. } => unreachable!(),
        };
    assert_ne!(first_source, second_source);
    assert_eq!(first_connection.policy.recipe_fingerprint, second_recipe);

    let mut recipe_drift = first_connection;
    recipe_drift.policy.adapter_id = SafePolicyString::new("oven.openai.chat").unwrap();
    assert_eq!(recipe_drift.policy.source_record_digest, first_source);
    assert_eq!(
        retained_family_match(&provider_id, &recipe_drift),
        RetainedFamilyMatch::RemovedWithoutRetainedFamilyMatch
    );
}

#[test]
fn harmless_catalog_refresh_reuses_store_credentials_with_new_source_provenance() {
    let temporary = TempDir::new().unwrap();
    let initial_catalog = catalog();
    let manager = ModelManager::new(
        BTreeMap::new(),
        Arc::clone(&initial_catalog),
        store(&temporary),
    )
    .unwrap();
    manager
        .connect(
            connect_request("refresh-source", "secret", &initial_catalog),
            |_, _| Ok(()),
        )
        .unwrap();
    let old_runtime = manager.current();
    let old_manifest = build_manifest(old_runtime.manifest_payload().unwrap()).unwrap();
    let old_blueprint = &old_manifest.payload.blueprints[0];
    let (old_source, old_recipe) = match &old_runtime
        .model(&old_blueprint.selection.model)
        .unwrap()
        .source
    {
        cookie_agent_models::manager::RuntimeProviderSource::Managed {
            source_record_digest,
            recipe_fingerprint,
            ..
        } => (source_record_digest.clone(), recipe_fingerprint.clone()),
        cookie_agent_models::manager::RuntimeProviderSource::Custom { .. } => unreachable!(),
    };

    let mut refreshed_catalog = (*initial_catalog).clone();
    refreshed_catalog.revision = revision("harmless-refresh");
    Arc::make_mut(&mut refreshed_catalog.providers)
        .get_mut(&ProviderId::new("openai").unwrap())
        .unwrap()
        .record
        .as_mut()
        .unwrap()
        .documentation_url = "https://example.test/refreshed-metadata".to_owned();
    let refreshed_catalog = Arc::new(refreshed_catalog);
    manager
        .reload_inputs(BTreeMap::new(), Arc::clone(&refreshed_catalog), |_| Ok(()))
        .unwrap();
    let refreshed_runtime = manager.current();
    assert_eq!(
        refreshed_runtime.providers()[0].effective_auth,
        EffectiveCredentialSource::ProviderStore
    );
    let refreshed_model = refreshed_runtime
        .model(&old_blueprint.selection.model)
        .unwrap();
    let (new_source, new_recipe) = match &refreshed_model.source {
        cookie_agent_models::manager::RuntimeProviderSource::Managed {
            source_record_digest,
            recipe_fingerprint,
            ..
        } => (source_record_digest.clone(), recipe_fingerprint.clone()),
        cookie_agent_models::manager::RuntimeProviderSource::Custom { .. } => unreachable!(),
    };
    assert_ne!(new_source, old_source);
    assert_eq!(new_recipe, old_recipe);

    let new_manifest = build_manifest(refreshed_runtime.manifest_payload().unwrap()).unwrap();
    let new_blueprint = &new_manifest.payload.blueprints[0];
    assert_eq!(new_blueprint.selection, old_blueprint.selection);
    assert_ne!(new_blueprint.source, old_blueprint.source);
    assert_eq!(
        new_blueprint.credential_binding,
        old_blueprint.credential_binding
    );
    let prepared = refreshed_runtime
        .resolve(&new_blueprint.selection)
        .unwrap()
        .prepare_request(oven_sdk::Request::new(Vec::new()));
    assert!(prepared.history.is_empty());
    assert_eq!(prepared.inference.temperature, None);

    let restarted =
        ModelManager::new(BTreeMap::new(), refreshed_catalog, store(&temporary)).unwrap();
    let restarted_runtime = restarted.current();
    assert_eq!(
        restarted_runtime.providers()[0].effective_auth,
        EffectiveCredentialSource::ProviderStore
    );
    restarted_runtime.resolve(&new_blueprint.selection).unwrap();
}

#[test]
fn removed_provider_without_exact_retained_match_cannot_rotate_credentials() {
    let source = TempDir::new().unwrap();
    let catalog = catalog();
    let source_manager =
        ModelManager::new(BTreeMap::new(), Arc::clone(&catalog), store(&source)).unwrap();
    source_manager
        .connect(
            connect_request("source-policy", "old-secret", &catalog),
            |_, _| Ok(()),
        )
        .unwrap();
    let provider_id = ProviderId::new("openai").unwrap();
    let mut policy = source_manager
        .current()
        .store()
        .provider(&provider_id)
        .unwrap()
        .policy
        .clone();

    let removed_catalog = empty_catalog();
    policy.catalog_revision = removed_catalog.revision.clone();
    policy.adapter_id = SafePolicyString::new("oven.openai.chat").unwrap();
    let target = TempDir::new().unwrap();
    let target_store = store(&target);
    let transaction = target_store.begin_transaction().unwrap();
    let snapshot = transaction.snapshot();
    let mutation = ConnectMutation {
        client_connect_id: ClientConnectId::new("install-drift").unwrap(),
        provider_id: provider_id.clone(),
        expected_catalog_revision: removed_catalog.revision.clone(),
        expectation: snapshot.expectation(),
        setup_values: BTreeMap::new(),
        auth_method: AuthMethodId::new("bearer-api-key-v1").unwrap(),
        auth_values: auth_values(&[("api_key", "old-secret")]),
        policy,
    };
    let ConnectProposal::Proposed(proposal) = transaction
        .propose_connect(&mutation, &removed_catalog.revision)
        .unwrap()
    else {
        panic!("new retained policy must propose");
    };
    transaction.commit(*proposal).unwrap();

    let manager = ModelManager::new(BTreeMap::new(), removed_catalog, target_store).unwrap();
    let current = manager.current();
    let state = &current.providers()[0];
    assert_eq!(
        state.retained_family_match,
        Some(RetainedFamilyMatch::RemovedWithoutRetainedFamilyMatch)
    );
    assert_eq!(
        state.support_reason.as_deref(),
        Some("removed_without_retained_recipe_match")
    );
    assert_eq!(state.effective_auth, EffectiveCredentialSource::Unavailable);
    let request = ProviderConnectRequest {
        provider_id: provider_id.clone(),
        expected_catalog_revision: manager.current().catalog().revision.clone(),
        setup_values: BTreeMap::new(),
        auth_method: AuthMethodId::new("bearer-api-key-v1").unwrap(),
        auth_values: auth_values(&[("api_key", "new-secret")]),
        client_connect_id: ClientConnectId::new("blocked-rotation").unwrap(),
    };
    assert!(matches!(
        manager.connect(request, |_, _| Ok(())),
        Err(ModelManagerError::RemovedWithoutRetainedRecipeMatch)
    ));
    assert_eq!(
        manager
            .current()
            .store()
            .provider(&provider_id)
            .unwrap()
            .credential(&AuthFieldName::new("api_key").unwrap()),
        Some("old-secret")
    );
}

#[tokio::test]
async fn dynamic_handles_execute_anthropic_and_openai_responses_and_build_vertex() {
    let temporary = TempDir::new().unwrap();
    let (anthropic_endpoint, anthropic_request) = mock_sse_server(
        concat!(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":1}}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"anthropic-ok\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
        )
        .to_owned(),
    )
    .await;
    let (responses_endpoint, responses_request) = mock_sse_server(
        concat!(
            "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"model\":\"test\"}}\n\n",
            "event: response.output_item.added\ndata: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"message\",\"id\":\"msg_1\",\"role\":\"assistant\",\"content\":[]}}\n\n",
            "event: response.output_text.delta\ndata: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"content_index\":0,\"delta\":\"responses-ok\"}\n\n",
            "event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"type\":\"message\",\"id\":\"msg_1\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"responses-ok\"}]}}\n\n",
            "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[{\"type\":\"message\",\"id\":\"msg_1\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"responses-ok\"}]}]}}\n\n"
        )
        .to_owned(),
    )
    .await;
    let model = |display: &str| {
        // The first-party Anthropic adaptor sends API version 2026-10-21, which has no sampling.
        let temperature = display != "Anthropic";
        format!(
            r#"display_name = "{display}"
capabilities = {{ input = ["text"], output = ["text"], context_tokens = 4096, output_tokens = 1024, tool_calling = true, parallel_tool_calls = false, structured_output = false, reasoning = false, temperature = {temperature}, top_p = false, seed = false, native_replay = "unsupported", media = {{}} }}
"#
        )
    };
    let authored = [
        (
            "custom.anthropic",
            format!(
                "source = \"custom\"\nendpoint = \"{anthropic_endpoint}\"\nadaptor = \"anthropic\"\nauth = {{ method = \"anthropic-api-key-v1\", values = {{ api_key = \"anthropic-secret\" }} }}\n\n[models.test]\n{}",
                model("Anthropic")
            ),
        ),
        (
            "custom.responses",
            format!(
                "source = \"custom\"\nendpoint = \"{responses_endpoint}\"\nadaptor = \"openai-responses\"\nauth = {{ method = \"bearer-api-key-v1\", values = {{ api_key = \"responses-secret\" }} }}\n\n[models.test]\n{}",
                model("Responses")
            ),
        ),
        (
            "custom.vertex",
            format!(
                "source = \"custom\"\nendpoint = \"http://127.0.0.1:9/v1\"\nadaptor = \"google-vertex-gemini\"\nsetup = {{ project = \"project-1\", location = \"us-central1\", resource = \"publishers/google\" }}\nauth = {{ method = \"oauth-access-token-v1\", values = {{ access_token = \"vertex-secret\" }} }}\n\n[models.gemini-test]\n{}",
                model("Vertex")
            ),
        ),
        (
            "custom.openai-chat",
            format!(
                "source = \"custom\"\nendpoint = \"http://127.0.0.1:9/v1\"\nadaptor = \"openai-chat\"\nauth = {{ method = \"bearer-api-key-v1\", values = {{ api_key = \"chat-key\" }} }}\n\n[models.test]\n{}",
                model("OpenAI Chat")
            ),
        ),
        (
            "custom.compatible",
            format!(
                "source = \"custom\"\nendpoint = \"http://127.0.0.1:9/v1\"\nadaptor = \"openai-compatible\"\nauth = {{ method = \"api-key-header-v1\", parameters = {{ header_name = \"x-api-key\" }}, values = {{ api_key = \"compatible-key\" }} }}\n\n[models.test]\n{}",
                model("Compatible")
            ),
        ),
        (
            "custom.google",
            format!(
                "source = \"custom\"\nendpoint = \"http://127.0.0.1:9/v1beta\"\nadaptor = \"google-gemini\"\nauth = {{ method = \"google-api-key-header-v1\", values = {{ api_key = \"google-key\" }} }}\n\n[models.gemini-test]\n{}",
                model("Google")
            ),
        ),
        (
            "custom.bedrock",
            format!(
                "source = \"custom\"\nendpoint = \"http://127.0.0.1:9\"\nadaptor = \"aws-bedrock-converse\"\nsetup = {{ region = \"us-east-1\" }}\nauth = {{ method = \"aws-sigv4-credentials-v1\", values = {{ access_key_id = \"access-key\", secret_access_key = \"secret-key\", session_token = \"session-token\" }} }}\n\n[models.test]\n{}",
                model("Bedrock")
            ),
        ),
        (
            "custom.azure-chat",
            format!(
                "source = \"custom\"\nendpoint = \"http://127.0.0.1:9\"\nadaptor = \"azure-openai-chat\"\nsetup = {{ deployment = \"chat-deployment\", api_version = \"2025-01-01\" }}\nauth = {{ method = \"azure-api-key-v1\", values = {{ api_key = \"azure-chat-key\" }} }}\n\n[models.test]\n{}",
                model("Azure Chat")
            ),
        ),
        (
            "custom.azure-responses",
            format!(
                "source = \"custom\"\nendpoint = \"http://127.0.0.1:9\"\nadaptor = \"azure-openai-responses\"\nsetup = {{ deployment = \"responses-deployment\", api_version = \"2025-03-01\" }}\nauth = {{ method = \"azure-api-key-v1\", values = {{ api_key = \"azure-responses-key\" }} }}\n\n[models.test]\n{}",
                model("Azure Responses")
            ),
        ),
        (
            "custom.cohere",
            format!(
                "source = \"custom\"\nendpoint = \"http://127.0.0.1:9/v2\"\nadaptor = \"cohere-v2-chat\"\nauth = {{ method = \"bearer-api-key-v1\", values = {{ api_key = \"cohere-key\" }} }}\n\n[models.test]\n{}",
                model("Cohere")
            ),
        ),
    ]
    .into_iter()
    .map(|(id, value)| {
        (
            ProviderId::new(id).unwrap(),
            toml::from_str::<ProviderDefinition>(&value).unwrap(),
        )
    })
    .collect();
    let manager = ModelManager::new(authored, empty_catalog(), store(&temporary)).unwrap();
    let request = oven_sdk::Request::new(vec![oven_sdk::HistoryTurn::user(
        oven_sdk::UserMessage::new(vec![oven_sdk::InputPart::Text(oven_sdk::TextPart::new(
            "hello",
        ))]),
    )]);
    for key in ["custom.anthropic/test", "custom.responses/test"] {
        manager
            .current()
            .resolve(&cookie_agent_identity::ModelSelection {
                model: key.parse().unwrap(),
                variant: None,
            })
            .unwrap()
            .model()
            .complete(request.clone(), oven_sdk::AbortSignal::default())
            .await
            .unwrap();
    }
    manager
        .current()
        .resolve(&cookie_agent_identity::ModelSelection {
            model: "custom.vertex/gemini-test".parse().unwrap(),
            variant: None,
        })
        .unwrap();
    for key in [
        "custom.openai-chat/test",
        "custom.compatible/test",
        "custom.google/gemini-test",
        "custom.bedrock/test",
        "custom.azure-chat/test",
        "custom.azure-responses/test",
        "custom.cohere/test",
    ] {
        manager
            .current()
            .resolve(&cookie_agent_identity::ModelSelection {
                model: key.parse().unwrap(),
                variant: None,
            })
            .unwrap();
    }
    let anthropic_request = anthropic_request.await.unwrap().to_ascii_lowercase();
    let responses_request = responses_request.await.unwrap().to_ascii_lowercase();
    assert!(anthropic_request.contains("x-api-key: anthropic-secret"));
    assert!(responses_request.contains("authorization: bearer responses-secret"));
    let debug = format!("{:?}", manager.current());
    for secret in ["anthropic-secret", "responses-secret", "vertex-secret"] {
        assert!(!debug.contains(secret));
    }
}

#[tokio::test]
async fn bedrock_toggle_variants_emit_distinct_reasoning_config_payloads() {
    let mut payloads = Vec::new();
    for (label, enabled) in [("enabled", true), ("disabled", false)] {
        let temporary = TempDir::new().unwrap();
        let (endpoint, captured) = capture_http_request().await;
        let definition = format!(
            r#"source = "custom"
endpoint = "{endpoint}"
adaptor = "aws-bedrock-converse"
setup = {{ region = "us-east-1" }}
auth = {{ method = "aws-sigv4-credentials-v1", values = {{ access_key_id = "access-key", secret_access_key = "secret-key" }} }}

[models.test]
display_name = "Bedrock"
capabilities = {{ input = ["text"], output = ["text"], context_tokens = 4096, output_tokens = 1024, tool_calling = true, parallel_tool_calls = false, structured_output = false, reasoning = true, temperature = false, top_p = false, seed = false, native_replay = "unsupported", media = {{}} }}
variants = {{ toggle = {{ reasoning = {{ type = "toggle", enabled = {enabled} }} }} }}
"#
        );
        let manager = ModelManager::new(
            BTreeMap::from([(
                ProviderId::new(format!("custom.{label}")).unwrap(),
                toml::from_str::<ProviderDefinition>(&definition).unwrap(),
            )]),
            empty_catalog(),
            store(&temporary),
        )
        .unwrap();
        let resolved = manager
            .current()
            .resolve(&cookie_agent_identity::ModelSelection {
                model: format!("custom.{label}/test").parse().unwrap(),
                variant: Some(cookie_agent_identity::VariantId::new("toggle").unwrap()),
            })
            .unwrap();
        let request = oven_sdk::Request::new(vec![oven_sdk::HistoryTurn::user(
            oven_sdk::UserMessage::new(vec![oven_sdk::InputPart::Text(oven_sdk::TextPart::new(
                "hello",
            ))]),
        )]);
        let _ = resolved
            .model()
            .complete(
                resolved.prepare_request(request),
                oven_sdk::AbortSignal::default(),
            )
            .await;
        payloads.push(captured.await.unwrap());
    }
    assert!(payloads[0].contains(r#""reasoningConfig":{"type":"enabled"}"#));
    assert!(payloads[1].contains(r#""reasoningConfig":{"type":"disabled"}"#));
    assert_ne!(payloads[0], payloads[1]);
}

#[test]
fn global_cloud_connections_are_executable_cross_workspace_and_disconnect_cleanly() {
    struct Case<'a> {
        provider: &'a str,
        npm: &'a str,
        environment: &'a [&'a str],
        model: &'a str,
        family: Option<&'a str>,
        setup: &'a [(&'a str, &'a str)],
        method: &'a str,
        credentials: &'a [(&'a str, &'a str)],
    }

    for case in [
        Case {
            provider: "amazon-bedrock",
            npm: "@ai-sdk/amazon-bedrock",
            environment: &[
                "AWS_ACCESS_KEY_ID",
                "AWS_BEARER_TOKEN_BEDROCK",
                "AWS_REGION",
                "AWS_SECRET_ACCESS_KEY",
            ],
            model: "anthropic.claude-3-5-sonnet-20241022-v2:0",
            family: None,
            setup: &[("region", "us-east-1")],
            method: "aws-sigv4-credentials-v1",
            credentials: &[
                ("access_key_id", "bedrock-access"),
                ("secret_access_key", "bedrock-secret"),
                ("session_token", "bedrock-session"),
            ],
        },
        Case {
            provider: "google-vertex",
            npm: "@ai-sdk/google-vertex",
            environment: &[
                "GOOGLE_APPLICATION_CREDENTIALS",
                "GOOGLE_VERTEX_LOCATION",
                "GOOGLE_VERTEX_PROJECT",
            ],
            model: "gemini-2.5-flash",
            family: Some("gemini-flash"),
            setup: &[
                ("location", "us-central1"),
                ("project", "project-1"),
                ("resource", "publishers/google"),
            ],
            method: "oauth-access-token-v1",
            credentials: &[("access_token", "vertex-token")],
        },
        Case {
            provider: "azure",
            npm: "@ai-sdk/azure",
            environment: &["AZURE_API_KEY", "AZURE_RESOURCE_NAME"],
            model: "gpt-5-mini",
            family: None,
            setup: &[
                ("api_version", "2025-03-01"),
                ("deployment", "gpt-5-mini"),
                ("resource_name", "example-resource"),
            ],
            method: "azure-api-key-v1",
            credentials: &[("api_key", "azure-secret")],
        },
    ] {
        let temporary = TempDir::new().unwrap();
        let catalog = cloud_catalog(
            case.provider,
            case.npm,
            case.environment,
            case.model,
            case.family,
        );
        let first =
            ModelManager::new(BTreeMap::new(), Arc::clone(&catalog), store(&temporary)).unwrap();
        let connected = first
            .connect(
                ProviderConnectRequest {
                    provider_id: ProviderId::new(case.provider).unwrap(),
                    expected_catalog_revision: catalog.revision.clone(),
                    setup_values: setup_values(case.setup),
                    auth_method: AuthMethodId::new(case.method).unwrap(),
                    auth_values: auth_values(case.credentials),
                    client_connect_id: ClientConnectId::new("cross-workspace-connect").unwrap(),
                },
                |_, _| Ok(()),
            )
            .unwrap();
        let stored_connection = connected
            .runtime
            .store()
            .provider(&ProviderId::new(case.provider).unwrap())
            .unwrap();
        let rebuilt_endpoint = stored_connection.policy.default_endpoint_identity.as_str();
        assert_eq!(
            connected.effective_auth,
            EffectiveCredentialSource::ProviderStore,
            "{} connection was not effective: {:?}, rebuilt endpoint={rebuilt_endpoint}",
            case.provider,
            connected
                .runtime
                .store()
                .provider(&ProviderId::new(case.provider).unwrap())
        );

        let second =
            ModelManager::new(BTreeMap::new(), Arc::clone(&catalog), store(&temporary)).unwrap();
        let provider_id = ProviderId::new(case.provider).unwrap();
        let model = cookie_agent_identity::ModelSelection {
            model: format!("{}/{}", case.provider, case.model).parse().unwrap(),
            variant: None,
        };
        let second_runtime = second.current();
        assert_eq!(
            second_runtime
                .providers()
                .iter()
                .find(|provider| provider.id == provider_id)
                .unwrap()
                .effective_auth,
            EffectiveCredentialSource::ProviderStore
        );
        assert_eq!(
            second_runtime.model(&model.model).unwrap().model.status,
            cookie_agent_models::compiler::CompiledModelStatus::Available
        );
        second_runtime.resolve(&model).unwrap();
        let debug = format!("{second_runtime:?} {:?}", second_runtime.store());
        for (_, secret) in case.credentials {
            assert!(!debug.contains(secret));
        }
        let connection = second_runtime.store().provider(&provider_id).unwrap();
        let disconnect = ProviderDisconnectRequest {
            provider_id: provider_id.clone(),
            expected_runtime_revision: second_runtime.runtime_revision().clone(),
            expected_provider_state_revision: second_runtime.provider_state_revision(),
            expected_connection_generation: Some(connection.connection_generation),
            client_request_id: ClientRequestId::new("cross-workspace-disconnect").unwrap(),
        };
        let removed = second
            .disconnect(disconnect.clone(), |_, _| Ok(()))
            .unwrap();
        assert!(!removed.replayed);
        assert_eq!(
            removed.effective_auth,
            EffectiveCredentialSource::Unavailable
        );
        assert!(removed.runtime.store().provider(&provider_id).is_none());
        assert!(removed.runtime.model(&model.model).is_none());
        assert!(removed.runtime.model_status(&model.model).is_some());
        assert!(removed.runtime.resolve(&model).is_err());

        let reopened = ModelManager::new(BTreeMap::new(), catalog, store(&temporary)).unwrap();
        let replay = reopened.disconnect(disconnect, |_, _| -> Result<(), ModelManagerError> {
            panic!("disconnect replay must not compile or publish")
        });
        assert!(replay.unwrap().replayed);
    }
}

#[test]
fn another_process_generation_is_recompiled_before_publication() {
    let temporary = TempDir::new().unwrap();
    let catalog = catalog();
    let first =
        ModelManager::new(BTreeMap::new(), Arc::clone(&catalog), store(&temporary)).unwrap();
    let second =
        ModelManager::new(BTreeMap::new(), Arc::clone(&catalog), store(&temporary)).unwrap();
    second
        .connect(connect_request("external", "one", &catalog), |_, _| Ok(()))
        .unwrap();
    let observed = first
        .reload_store_if_changed(|candidate| {
            assert!(
                candidate
                    .store()
                    .provider(&ProviderId::new("openai").unwrap())
                    .is_some()
            );
            Ok("provider_store_changed+provider_store_reloaded")
        })
        .unwrap()
        .unwrap();
    assert_eq!(observed.1, "provider_store_changed+provider_store_reloaded");
    assert_eq!(
        first.current().store().generation(),
        second.current().store().generation()
    );
}

#[test]
fn authored_auth_outranks_store_and_survives_disconnect() {
    let temporary = TempDir::new().unwrap();
    let catalog = catalog();
    let provider_id = ProviderId::new("openai").unwrap();
    let authored = BTreeMap::from([(
        provider_id.clone(),
        toml::from_str::<ProviderDefinition>(
            "source = \"models_dev\"\napi_key = \"authored-secret\"\n",
        )
        .unwrap(),
    )]);
    let manager = ModelManager::new(authored, Arc::clone(&catalog), store(&temporary)).unwrap();
    let connected = manager
        .connect(
            connect_request("stored-too", "stored-secret", &catalog),
            |_, _| Ok(()),
        )
        .unwrap();
    assert_eq!(
        connected.effective_auth,
        EffectiveCredentialSource::AuthoredApiKey
    );
    let connection = connected.runtime.store().provider(&provider_id).unwrap();
    let disconnect = ProviderDisconnectRequest {
        provider_id: provider_id.clone(),
        expected_runtime_revision: connected.runtime.runtime_revision().clone(),
        expected_provider_state_revision: connected.runtime.provider_state_revision(),
        expected_connection_generation: Some(connection.connection_generation),
        client_request_id: ClientRequestId::new("remove-stored").unwrap(),
    };
    let result = manager.disconnect(disconnect, |_, _| Ok(())).unwrap();
    assert_eq!(
        result.effective_auth,
        EffectiveCredentialSource::AuthoredApiKey
    );
    assert!(result.runtime.store().provider(&provider_id).is_none());
    let model = result.runtime.models().keys().next().unwrap().clone();
    result
        .runtime
        .resolve(&cookie_agent_identity::ModelSelection {
            model,
            variant: None,
        })
        .unwrap();
}

#[test]
fn absent_disconnect_is_durable_replayable_and_conflicts_on_changed_payload() {
    let temporary = TempDir::new().unwrap();
    let catalog = catalog();
    let manager = ModelManager::new(BTreeMap::new(), catalog, store(&temporary)).unwrap();
    let before = manager.current();
    let request = ProviderDisconnectRequest {
        provider_id: ProviderId::new("groq").unwrap(),
        expected_runtime_revision: before.runtime_revision().clone(),
        expected_provider_state_revision: before.provider_state_revision(),
        expected_connection_generation: None,
        client_request_id: ClientRequestId::new("absent").unwrap(),
    };
    let first = manager.disconnect(request.clone(), |_, _| Ok(())).unwrap();
    assert!(!first.replayed);
    let replay = manager
        .disconnect(request, |_, _| -> Result<(), ModelManagerError> {
            panic!("replay must not publish")
        })
        .unwrap();
    assert!(replay.replayed);
    let conflict = ProviderDisconnectRequest {
        provider_id: ProviderId::new("openai").unwrap(),
        expected_runtime_revision: before.runtime_revision().clone(),
        expected_provider_state_revision: before.provider_state_revision(),
        expected_connection_generation: None,
        client_request_id: ClientRequestId::new("absent").unwrap(),
    };
    assert!(manager.disconnect(conflict, |_, _| Ok(())).is_err());
}

#[test]
fn retained_store_connection_survives_catalog_removal_and_disconnects() {
    let temporary = TempDir::new().unwrap();
    let catalog = catalog();
    let manager =
        ModelManager::new(BTreeMap::new(), Arc::clone(&catalog), store(&temporary)).unwrap();
    manager
        .connect(connect_request("retained", "one", &catalog), |_, _| Ok(()))
        .unwrap();
    let model = manager.current().models().keys().next().unwrap().clone();

    let removed_catalog = empty_catalog();
    let restarted = ModelManager::new(
        BTreeMap::new(),
        Arc::clone(&removed_catalog),
        store(&temporary),
    )
    .unwrap();
    let removed_runtime = restarted.current();
    assert!(removed_runtime.model(&model).is_none());
    assert_eq!(
        removed_runtime.providers()[0].retained_family_match,
        Some(RetainedFamilyMatch::SupportedRemoved)
    );
    assert_eq!(removed_runtime.providers()[0].support_reason, None);
    assert_eq!(
        removed_runtime.providers()[0].effective_auth,
        EffectiveCredentialSource::ProviderStore
    );
    let reconnected = restarted
        .connect(
            connect_request("removed-reconnect", "rotated", &removed_catalog),
            |_, _| Ok(()),
        )
        .unwrap();
    assert_eq!(
        reconnected.effective_auth,
        EffectiveCredentialSource::ProviderStore
    );
    let removed_runtime = reconnected.runtime;
    assert!(removed_runtime.model(&model).is_none());

    let provider_id = ProviderId::new("openai").unwrap();
    let connection = removed_runtime.store().provider(&provider_id).unwrap();
    let disconnected = restarted
        .disconnect(
            ProviderDisconnectRequest {
                provider_id: provider_id.clone(),
                expected_runtime_revision: removed_runtime.runtime_revision().clone(),
                expected_provider_state_revision: removed_runtime.provider_state_revision(),
                expected_connection_generation: Some(connection.connection_generation),
                client_request_id: ClientRequestId::new("remove-retained").unwrap(),
            },
            |_, _| Ok(()),
        )
        .unwrap();
    assert!(
        disconnected
            .runtime
            .store()
            .provider(&provider_id)
            .is_none()
    );
    assert!(disconnected.runtime.providers().is_empty());
}

#[test]
fn nested_family_manifest_records_effective_npm_and_resolves_store_auth() {
    let temporary = TempDir::new().unwrap();
    let mut catalog = (*cloud_catalog(
        "azure",
        "@ai-sdk/azure",
        &["AZURE_API_KEY", "AZURE_RESOURCE_NAME"],
        "claude-model",
        None,
    ))
    .clone();
    let provider = Arc::make_mut(&mut catalog.providers)
        .values_mut()
        .next()
        .unwrap()
        .record
        .as_mut()
        .unwrap();
    provider
        .models
        .values_mut()
        .next()
        .unwrap()
        .record
        .as_mut()
        .unwrap()
        .provider = Some(cookie_agent_models::catalog::CatalogModelProviderMetadata {
        npm: Some("@ai-sdk/anthropic".to_owned()),
        api: Some("https://${AZURE_RESOURCE_NAME}.services.ai.azure.com/anthropic/v1".to_owned()),
        shape: None,
    });
    let catalog = Arc::new(catalog);
    let manager =
        ModelManager::new(BTreeMap::new(), Arc::clone(&catalog), store(&temporary)).unwrap();
    manager
        .connect(
            ProviderConnectRequest {
                provider_id: ProviderId::new("azure").unwrap(),
                expected_catalog_revision: catalog.revision.clone(),
                setup_values: setup_values(&[("resource_name", "example")]),
                auth_method: AuthMethodId::new("azure-api-key-v1").unwrap(),
                auth_values: auth_values(&[("api_key", "secret")]),
                client_connect_id: ClientConnectId::new("nested-family").unwrap(),
            },
            |_, _| Ok(()),
        )
        .unwrap();
    let runtime = manager.current();
    let manifest = build_manifest(runtime.manifest_payload().unwrap()).unwrap();
    let blueprint = &manifest.payload.blueprints[0];
    let FrozenProviderSource::Managed { package_claim, .. } = &blueprint.source else {
        panic!("expected managed source")
    };
    assert_eq!(package_claim, "@ai-sdk/anthropic");
    assert_eq!(blueprint.auth_method.as_str(), "anthropic-api-key-v1");
    let selection = blueprint.selection.clone();
    drop(runtime);
    drop(manager);
    let reopened =
        ModelManager::new(BTreeMap::new(), Arc::clone(&catalog), store(&temporary)).unwrap();
    let reopened_runtime = reopened.current();
    assert_eq!(
        reopened_runtime.providers()[0].effective_auth,
        EffectiveCredentialSource::ProviderStore
    );
    let resolved = reopened_runtime.resolve(&selection).unwrap();
    assert_eq!(
        resolved.adapter_family(),
        OvenAdapterFamily::AnthropicCompatible
    );
}

#[test]
fn bedrock_mantle_bearer_connection_constructs_responses_executable() {
    let temporary = TempDir::new().unwrap();
    let mut catalog = (*cloud_catalog(
        "amazon-bedrock",
        "@ai-sdk/amazon-bedrock",
        &[
            "AWS_ACCESS_KEY_ID",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_REGION",
            "AWS_BEARER_TOKEN_BEDROCK",
        ],
        "openai.gpt-5.4",
        None,
    ))
    .clone();
    Arc::make_mut(&mut catalog.providers)
        .values_mut()
        .next()
        .unwrap()
        .record
        .as_mut()
        .unwrap()
        .models
        .values_mut()
        .next()
        .unwrap()
        .record
        .as_mut()
        .unwrap()
        .provider = Some(cookie_agent_models::catalog::CatalogModelProviderMetadata {
        npm: Some("@ai-sdk/amazon-bedrock/mantle".to_owned()),
        api: Some("https://bedrock-mantle.${AWS_REGION}.api.aws/openai/v1".to_owned()),
        shape: Some("responses".to_owned()),
    });
    let catalog = Arc::new(catalog);
    let manager =
        ModelManager::new(BTreeMap::new(), Arc::clone(&catalog), store(&temporary)).unwrap();
    manager
        .connect(
            ProviderConnectRequest {
                provider_id: ProviderId::new("amazon-bedrock").unwrap(),
                expected_catalog_revision: catalog.revision.clone(),
                setup_values: setup_values(&[("region", "us-east-1")]),
                auth_method: AuthMethodId::new("bearer-api-key-v1").unwrap(),
                auth_values: auth_values(&[("api_key", "bedrock-api-key")]),
                client_connect_id: ClientConnectId::new("bedrock-mantle-bearer").unwrap(),
            },
            |_, _| Ok(()),
        )
        .unwrap();
    let runtime = manager.current();
    let model = runtime.models().values().next().unwrap();
    assert_eq!(model.model.auth.method, "bearer-api-key-v1");
    assert_eq!(model.model.adapter, OvenAdapterFamily::OpenaiResponses);
    runtime
        .resolve(&cookie_agent_identity::ModelSelection {
            model: model.key.clone(),
            variant: None,
        })
        .unwrap();
}

#[test]
fn authored_base_url_never_falls_through_to_store_on_reload() {
    let temporary = TempDir::new().unwrap();
    let catalog = catalog();
    let provider_id = ProviderId::new("openai").unwrap();
    let authored = BTreeMap::from([(
        provider_id.clone(),
        toml::from_str::<ProviderDefinition>(
            "source = \"models_dev\"\nbase_url = \"https://gateway.example/v1\"\napi_key = \"authored\"\n",
        )
        .unwrap(),
    )]);
    let manager = ModelManager::new(authored, Arc::clone(&catalog), store(&temporary)).unwrap();
    manager
        .connect(
            connect_request("stored-fallback", "stored", &catalog),
            |_, _| Ok(()),
        )
        .unwrap();
    let before = manager.current();
    let mut changed = before.authored().clone();
    let ProviderDefinition::ModelsDev(provider) = changed.get_mut(&provider_id).unwrap() else {
        unreachable!()
    };
    provider.api_key = None;
    provider.auth_override = None;
    assert!(
        manager
            .reload_inputs(changed, Arc::clone(&catalog), |_| Ok(()))
            .is_err()
    );
    assert_eq!(
        manager.current().runtime_revision(),
        before.runtime_revision()
    );
    assert!(manager.current().store().provider(&provider_id).is_some());
}

#[test]
fn manifest_variants_are_self_contained_and_resolve_live() {
    let temporary = TempDir::new().unwrap();
    let provider_id = ProviderId::new("custom.decimal").unwrap();
    let definition = toml::from_str::<ProviderDefinition>(
        r#"source = "custom"
endpoint = "http://127.0.0.1:9/v1"
adaptor = "openai-compatible"
auth = { method = "no-auth-v1", values = {} }

[models.test]
display_name = "Decimal Model"
capabilities = { input = ["text"], output = ["text"], context_tokens = 4096, output_tokens = 1024, tool_calling = true, parallel_tool_calls = false, structured_output = false, reasoning = false, temperature = true, top_p = true, seed = false, native_replay = "unsupported", media = {} }
generation_options = { temperature = 0.7, top_p = 0.125 }
variants = { precise = { generation_options = { temperature = 1.25, top_p = 0.5 } } }
"#,
    )
    .unwrap();
    let manager = ModelManager::new(
        BTreeMap::from([(provider_id, definition)]),
        empty_catalog(),
        store(&temporary),
    )
    .unwrap();
    let runtime = manager.current();
    let payload = runtime.manifest_payload().unwrap();
    let encoded = serde_json::to_value(&payload).unwrap();
    assert_eq!(
        encoded["blueprints"][0]["defaults"]["request"]["temperature"],
        "0.7"
    );
    assert_eq!(
        encoded["blueprints"][0]["defaults"]["request"]["top_p"],
        "0.125"
    );
    assert_eq!(
        encoded["blueprints"][0]["variants"][0]["defaults"]["request"]["temperature"],
        "1.25"
    );
    assert_eq!(
        encoded["blueprints"][0]["variants"][0]["defaults"]["request"]["top_p"],
        "0.5"
    );
    assert!(
        !serde_json::to_string(&payload)
            .unwrap()
            .contains("auth_values")
    );

    let manifest = build_manifest(payload).unwrap();
    let mut old_shape = serde_json::to_value(&*manifest).unwrap();
    old_shape["payload"]["blueprints"][0]["variants"][0]
        .as_object_mut()
        .unwrap()
        .remove("static_headers");
    let old_shape: ModelSnapshotManifestV1 = serde_json::from_value(old_shape).unwrap();
    assert!(
        old_shape.payload.blueprints[0].variants[0]
            .static_headers
            .is_empty()
    );
    let blueprint = &manifest.payload.blueprints[0];
    assert_eq!(blueprint.variants.len(), 1);
    assert_eq!(blueprint.variants[0].descriptor, blueprint.descriptor);
    assert_ne!(
        blueprint.variants[0].selection_fingerprint,
        blueprint.selection_fingerprint
    );

    let base = frozen_binding(
        manifest.revision.clone(),
        blueprint,
        blueprint.selection.clone(),
    )
    .unwrap();
    let variant = frozen_binding(
        manifest.revision.clone(),
        blueprint,
        cookie_agent_identity::ModelSelection {
            model: blueprint.selection.model.clone(),
            variant: Some(blueprint.variants[0].id.clone()),
        },
    )
    .unwrap();
    for (binding, temperature) in [(&base, 0.7_f32), (&variant, 1.25_f32)] {
        let resolved = runtime.resolve(&binding.selection).unwrap();
        assert_eq!(resolved.selection(), &binding.selection);
        let prepared = resolved.prepare_request(oven_sdk::Request::new(Vec::new()));
        assert_eq!(prepared.inference.temperature, Some(f64::from(temperature)));
    }

    // Variant defaults are covered by the variant fingerprints and the
    // manifest revision, so changing them yields a distinct manifest.
    let mut changed_payload = manifest.payload.clone();
    changed_payload.blueprints[0].variants[0]
        .defaults
        .request
        .temperature = Some(NormalizedDecimal::from_f32(1.75).unwrap());
    let changed = build_manifest(changed_payload).unwrap();
    assert_ne!(changed.revision, manifest.revision);
    let changed_blueprint = &changed.payload.blueprints[0];
    assert_eq!(
        changed_blueprint.behavior_fingerprint,
        blueprint.behavior_fingerprint
    );
    assert_ne!(
        changed_blueprint.variants[0].behavior_fingerprint,
        blueprint.variants[0].behavior_fingerprint
    );
    assert_ne!(
        changed_blueprint.blueprint_fingerprint,
        blueprint.blueprint_fingerprint
    );
}

fn header_map(values: &[(&str, &str)]) -> BTreeMap<HeaderName, SafeStaticHeaderValue> {
    values
        .iter()
        .map(|(name, value)| {
            (
                HeaderName::new(*name).unwrap(),
                SafeStaticHeaderValue::new(*value).unwrap(),
            )
        })
        .collect()
}

#[test]
fn variant_header_overrides_and_deletions_reach_bindings() {
    let temporary = TempDir::new().unwrap();
    let provider_id = ProviderId::new("custom.headers").unwrap();
    let definition = toml::from_str::<ProviderDefinition>(
        r#"source = "custom"
endpoint = "http://127.0.0.1:9/v1"
adaptor = "openai-compatible"
auth = { method = "no-auth-v1", values = {} }
headers = { x-shared = "base", x-delete = "inherited" }

[models.test]
display_name = "Header Model"
capabilities = { input = ["text"], output = ["text"], context_tokens = 4096, output_tokens = 1024, tool_calling = true, parallel_tool_calls = false, structured_output = false, reasoning = false, temperature = true, top_p = true, seed = false, native_replay = "unsupported", media = {} }
variants = { override = { headers = { x-shared = "variant" } }, deleted = { headers = { x-delete = "" } } }
"#,
    )
    .unwrap();
    let manager = ModelManager::new(
        BTreeMap::from([(provider_id, definition)]),
        empty_catalog(),
        store(&temporary),
    )
    .unwrap();
    let runtime = manager.current();
    let manifest = build_manifest(runtime.manifest_payload().unwrap()).unwrap();
    let blueprint = &manifest.payload.blueprints[0];

    let mut bindings = BTreeMap::new();
    for variant in &blueprint.variants {
        let selection = cookie_agent_identity::ModelSelection {
            model: blueprint.selection.model.clone(),
            variant: Some(variant.id.clone()),
        };
        let binding = frozen_binding(manifest.revision.clone(), blueprint, selection).unwrap();
        let resolved = runtime.resolve(&binding.selection).unwrap();
        assert_eq!(resolved.selection(), &binding.selection);
        bindings.insert(variant.id.as_str().to_owned(), binding);
    }

    assert_eq!(
        bindings["override"].static_headers
            [&cookie_agent_protocol::HeaderName::new("x-shared").unwrap()]
            .as_str(),
        "variant"
    );
    assert!(
        !bindings["deleted"]
            .static_headers
            .contains_key(&cookie_agent_protocol::HeaderName::new("x-delete").unwrap())
    );
}

#[test]
fn managed_shipped_headers_reach_manifest_blueprints() {
    let temporary = TempDir::new().unwrap();
    let provider_id = ProviderId::new("openai").unwrap();
    let definition =
        toml::from_str::<ProviderDefinition>("source = \"models_dev\"\napi_key = \"test-key\"\n")
            .unwrap();
    let shipped = header_map(&[
        (
            "user-agent",
            concat!("cookie-agent/", env!("CARGO_PKG_VERSION")),
        ),
        ("x-session-id", "${session_id}"),
        ("x-session-affinity", "${session_id}"),
        ("x-opencode-session", "${session_id}"),
        ("x-session-parent-id", "${parent_session_id}"),
    ]);
    let manager = ModelManager::new_with_headers(
        BTreeMap::from([(provider_id, definition)]),
        shipped.clone(),
        catalog(),
        store(&temporary),
    )
    .unwrap();
    let runtime = manager.current();
    let manifest = build_manifest(runtime.manifest_payload().unwrap()).unwrap();
    let blueprint = &manifest.payload.blueprints[0];
    assert_eq!(blueprint.static_headers.len(), shipped.len());
    for (name, value) in &shipped {
        assert_eq!(
            blueprint
                .static_headers
                .iter()
                .find(|(candidate, _)| candidate.as_str() == name.as_str())
                .map(|(_, value)| value.as_str()),
            Some(value.as_str())
        );
    }
    let binding = frozen_binding(
        manifest.revision.clone(),
        blueprint,
        blueprint.selection.clone(),
    )
    .unwrap();
    assert_eq!(binding.static_headers, blueprint.static_headers);
    runtime.resolve(&binding.selection).unwrap();
}

#[tokio::test]
async fn bedrock_claude_variants_send_anthropic_thinking_and_others_reasoning_config() {
    let cases = [
        (
            "anthropic.claude-sonnet-4-6",
            r#"{ type = "effort", value = "high" }"#,
            serde_json::json!({
                "thinking": { "type": "adaptive", "display": "summarized" },
                "output_config": { "effort": "high" }
            }),
        ),
        (
            "us.anthropic.claude-opus-4-7",
            r#"{ type = "toggle", enabled = true }"#,
            serde_json::json!({ "thinking": { "type": "adaptive", "display": "summarized" } }),
        ),
        (
            "us.anthropic.claude-opus-4-7",
            r#"{ type = "toggle", enabled = false }"#,
            serde_json::json!({ "thinking": { "type": "disabled" } }),
        ),
        (
            "anthropic.claude-sonnet-4-6",
            r#"{ type = "budget_tokens", value = 4096 }"#,
            serde_json::json!({ "thinking": { "type": "enabled", "budget_tokens": 4096 } }),
        ),
        // Claude before 4.6 accepts only manual budgets.
        (
            "anthropic.claude-sonnet-4-5-20250929-v1:0",
            r#"{ type = "effort", value = "high" }"#,
            serde_json::json!({
                "thinking": { "type": "enabled", "budget_tokens": 16000 },
                "output_config": { "effort": "high" }
            }),
        ),
        // Other Bedrock families keep Bedrock's own reasoningConfig.
        (
            "amazon.nova-2-lite-v1:0",
            r#"{ type = "effort", value = "high" }"#,
            serde_json::json!({ "reasoningConfig": { "maxReasoningEffort": "high" } }),
        ),
    ];
    for (index, (model_id, reasoning, expected)) in cases.into_iter().enumerate() {
        let temporary = TempDir::new().unwrap();
        let (endpoint, captured) = capture_http_request().await;
        let definition = format!(
            r#"source = "custom"
endpoint = "{endpoint}"
adaptor = "aws-bedrock-converse"
setup = {{ region = "us-east-1" }}
auth = {{ method = "aws-sigv4-credentials-v1", values = {{ access_key_id = "access-key", secret_access_key = "secret-key" }} }}

[models.claude]
model_id = "{model_id}"
display_name = "Claude"
capabilities = {{ input = ["text"], output = ["text"], context_tokens = 200000, output_tokens = 64000, tool_calling = true, parallel_tool_calls = true, structured_output = false, reasoning = true, temperature = false, top_p = false, seed = false, media = {{}} }}
generation_options = {{ max_output_tokens = 16384 }}
variants = {{ picked = {{ reasoning = {reasoning} }} }}
"#
        );
        let provider_id = ProviderId::new(format!("custom.bedrock-{index}")).unwrap();
        let manager = ModelManager::new(
            BTreeMap::from([(
                provider_id.clone(),
                toml::from_str::<ProviderDefinition>(&definition).unwrap(),
            )]),
            empty_catalog(),
            store(&temporary),
        )
        .unwrap();
        let runtime = manager.current();
        let model = &runtime.models().values().next().unwrap().model;
        // Signed Claude thinking must be replayed during tool use.
        assert_eq!(
            model.capabilities.native_replay,
            if model_id.contains("claude") {
                cookie_agent_models::ReplayCapability::Required
            } else {
                cookie_agent_models::ReplayCapability::Optional
            }
        );
        let resolved = runtime
            .resolve(&cookie_agent_identity::ModelSelection {
                model: format!("{provider_id}/claude").parse().unwrap(),
                variant: Some(cookie_agent_identity::VariantId::new("picked").unwrap()),
            })
            .unwrap();
        let request = oven_sdk::Request::new(vec![oven_sdk::HistoryTurn::user(
            oven_sdk::UserMessage::new(vec![oven_sdk::InputPart::Text(oven_sdk::TextPart::new(
                "hello",
            ))]),
        )]);
        let error = resolved
            .model()
            .complete(
                resolved.prepare_request(request),
                oven_sdk::AbortSignal::default(),
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.diagnostics.http_status,
            Some(500),
            "{model_id} {reasoning}: {error:?}"
        );
        let wire = captured.await.unwrap();
        let body: serde_json::Value =
            serde_json::from_str(wire.split_once("\r\n\r\n").unwrap().1).unwrap();
        assert_eq!(
            body["additionalModelRequestFields"], expected,
            "{model_id} {reasoning}"
        );
        assert!(body.get("reasoningConfig").is_none());
    }
}

/// Catalog with one OpenAI-compatible provider whose single model is routed to
/// another npm family at `model_api` (a mixed gateway such as zenmux or ofox).
fn mixed_gateway_catalog(
    provider_api: &str,
    model_npm: &str,
    model_api: Option<&str>,
) -> Arc<CatalogSnapshot> {
    let mut snapshot = (*cloud_catalog(
        "mixed",
        "@ai-sdk/openai-compatible",
        &["MIXED_API_KEY"],
        "claude-test",
        None,
    ))
    .clone();
    let record = Arc::make_mut(&mut snapshot.providers)
        .values_mut()
        .next()
        .unwrap()
        .record
        .as_mut()
        .unwrap();
    record.api = Some(provider_api.to_owned());
    record
        .models
        .values_mut()
        .next()
        .unwrap()
        .record
        .as_mut()
        .unwrap()
        .provider = Some(cookie_agent_models::catalog::CatalogModelProviderMetadata {
        npm: Some(model_npm.to_owned()),
        api: model_api.map(str::to_owned),
        shape: None,
    });
    Arc::new(snapshot)
}

async fn dispatch_captured(manager: &ModelManager, key: &str) {
    let resolved = manager
        .current()
        .resolve(&cookie_agent_identity::ModelSelection {
            model: key.parse().unwrap(),
            variant: None,
        })
        .unwrap();
    let request = oven_sdk::Request::new(vec![oven_sdk::HistoryTurn::user(
        oven_sdk::UserMessage::new(vec![oven_sdk::InputPart::Text(oven_sdk::TextPart::new(
            "hello",
        ))]),
    )]);
    let _ = resolved
        .model()
        .complete(
            resolved.prepare_request(request),
            oven_sdk::AbortSignal::default(),
        )
        .await;
}

#[tokio::test]
async fn anthropic_models_in_bearer_providers_send_x_api_key() {
    let temporary = TempDir::new().unwrap();
    let (endpoint, captured) = capture_http_request().await;
    let catalog = mixed_gateway_catalog(
        &format!("{endpoint}/v1"),
        "@ai-sdk/anthropic",
        Some(&format!("{endpoint}/anthropic/v1")),
    );
    let authored = BTreeMap::from([(
        ProviderId::new("mixed").unwrap(),
        toml::from_str::<ProviderDefinition>("source = \"models_dev\"\napi_key = \"mixed-key\"\n")
            .unwrap(),
    )]);
    let manager = ModelManager::new(authored, catalog, store(&temporary)).unwrap();
    let model = manager
        .current()
        .models()
        .values()
        .next()
        .unwrap()
        .model
        .clone();
    assert_eq!(model.adapter, OvenAdapterFamily::AnthropicCompatible);
    assert_eq!(model.auth.method, "anthropic-api-key-v1");
    dispatch_captured(&manager, "mixed/claude-test").await;
    let request = captured.await.unwrap().to_ascii_lowercase();
    assert!(
        request.starts_with("post /anthropic/v1/messages "),
        "{request}"
    );
    assert!(request.contains("x-api-key: mixed-key\r\n"), "{request}");
    assert!(!request.contains("authorization:"), "{request}");
}

/// One-model managed provider catalog for local-server tests.
fn local_catalog(npm: &str, environment: &[&str], api: Option<&str>) -> Arc<CatalogSnapshot> {
    let mut snapshot = (*cloud_catalog("local", npm, environment, "local-model", None)).clone();
    Arc::make_mut(&mut snapshot.providers)
        .values_mut()
        .next()
        .unwrap()
        .record
        .as_mut()
        .unwrap()
        .api = api.map(str::to_owned);
    Arc::new(snapshot)
}

async fn assert_local_no_auth_dispatch(
    catalog: Arc<CatalogSnapshot>,
    authored: BTreeMap<ProviderId, ProviderDefinition>,
    captured: tokio::task::JoinHandle<String>,
) {
    let temporary = TempDir::new().unwrap();
    for definition in authored.values() {
        definition
            .validate_for(&ProviderId::new("local").unwrap())
            .unwrap();
    }
    let manager = ModelManager::new(authored, catalog, store(&temporary)).unwrap();
    let runtime = manager.current();
    assert_eq!(
        runtime.providers()[0].effective_auth,
        EffectiveCredentialSource::NoAuth
    );
    let model = &runtime.models().values().next().unwrap().model;
    assert_eq!(
        model.status,
        cookie_agent_models::compiler::CompiledModelStatus::Available
    );
    assert_eq!(model.auth.method, "no-auth-v1");
    dispatch_captured(&manager, "local/local-model").await;
    let request = captured.await.unwrap().to_ascii_lowercase();
    assert!(
        request.starts_with("post /v1/chat/completions"),
        "{request}"
    );
    assert!(!request.contains("authorization:"), "{request}");
}

#[tokio::test]
async fn loopback_catalog_provider_runs_without_credentials() {
    // LM Studio's catalog entry names an API-key variable but serves on
    // loopback; authoring the provider opts in without a key.
    let (endpoint, captured) = capture_http_request().await;
    let catalog = local_catalog(
        "@ai-sdk/openai-compatible",
        &["LMSTUDIO_API_KEY"],
        Some(&format!("{endpoint}/v1")),
    );
    let temporary = TempDir::new().unwrap();
    let unauthored =
        ModelManager::new(BTreeMap::new(), Arc::clone(&catalog), store(&temporary)).unwrap();
    assert_eq!(
        unauthored.current().providers()[0].effective_auth,
        EffectiveCredentialSource::Unavailable
    );
    let authored = BTreeMap::from([(
        ProviderId::new("local").unwrap(),
        toml::from_str::<ProviderDefinition>("source = \"models_dev\"\n").unwrap(),
    )]);
    assert_local_no_auth_dispatch(catalog, authored, captured).await;
}

#[tokio::test]
async fn loopback_http_base_url_runs_without_credentials() {
    // QVAC has no catalog endpoint; the local server comes from base_url.
    let (endpoint, captured) = capture_http_request().await;
    let endpoint = endpoint.replace("127.0.0.1", "localhost");
    let catalog = local_catalog("@qvac/ai-sdk-provider", &["QVAC_API_KEY"], None);
    let authored = BTreeMap::from([(
        ProviderId::new("local").unwrap(),
        toml::from_str::<ProviderDefinition>(&format!(
            "source = \"models_dev\"\nbase_url = \"{endpoint}/v1\"\n"
        ))
        .unwrap(),
    )]);
    assert_local_no_auth_dispatch(catalog, authored, captured).await;
}

#[test]
fn remote_providers_still_need_credentials_and_https() {
    let temporary = TempDir::new().unwrap();
    let catalog = local_catalog(
        "@ai-sdk/openai-compatible",
        &["REMOTE_API_KEY"],
        Some("https://remote.example/v1"),
    );
    let manager =
        ModelManager::new(BTreeMap::new(), Arc::clone(&catalog), store(&temporary)).unwrap();
    assert_eq!(
        manager.current().providers()[0].effective_auth,
        EffectiveCredentialSource::Unavailable
    );
    // A catalog entry without credential variables needs none.
    let open = local_catalog(
        "@ai-sdk/openai-compatible",
        &[],
        Some("https://open.example/v1"),
    );
    let manager = ModelManager::new(BTreeMap::new(), open, store(&temporary)).unwrap();
    assert_eq!(
        manager.current().providers()[0].effective_auth,
        EffectiveCredentialSource::NoAuth
    );
    for (base_url, auth) in [
        ("https://gateway.example/v1", ""),
        ("http://gateway.example/v1", "api_key = \"secret\"\n"),
        ("http://127.0.0.2/v1", "api_key = \"secret\"\n"),
    ] {
        let Ok(definition) = toml::from_str::<ProviderDefinition>(&format!(
            "source = \"models_dev\"\nbase_url = \"{base_url}\"\n{auth}"
        )) else {
            continue;
        };
        let rejected = definition
            .validate_for(&ProviderId::new("local").unwrap())
            .is_err()
            || ModelManager::new(
                BTreeMap::from([(ProviderId::new("local").unwrap(), definition)]),
                Arc::clone(&catalog),
                store(&temporary),
            )
            .is_err();
        assert!(rejected, "{base_url}");
    }
}

fn offline_chatgpt(temporary: &TempDir) -> Arc<cookie_agent_models::chatgpt::ChatGptCredentials> {
    cookie_agent_models::chatgpt::ChatGptCredentials::open(
        cookie_agent_models::secure_store::SecureDirectory::open_in(temporary.path(), "chatgpt")
            .unwrap(),
        cookie_agent_models::chatgpt::ChatGptEndpoints::default(),
        reqwest::Client::new(),
    )
    .unwrap()
}

/// A ChatGPT sign-in of account `subject`, as a completed sign-in stores it.
fn signed_in_chatgpt(
    temporary: &TempDir,
    subject: &str,
) -> Arc<cookie_agent_models::chatgpt::ChatGptCredentials> {
    let directory =
        cookie_agent_models::secure_store::SecureDirectory::open_in(temporary.path(), "chatgpt")
            .unwrap();
    let file = serde_json::json!({
        "version": 1,
        "host": {"ext_agent_host_id": "urn:uuid:host", "client_id": "oaiapp_issued"},
        "account": {
            "issuer": "https://auth.openai.com",
            "subject": subject,
            "email": null,
            "access_token": "access",
            "expires_at": 4_000_000_000_u64,
            "earliest_refresh_at": null,
            "refresh_token": "refresh",
            "scopes": [],
            "saved_at": 0,
            "needs_sign_in": false,
        },
    });
    directory
        .lock("chatgpt-sign-in.lock")
        .unwrap()
        .atomic_replace("chatgpt-sign-in.json", file.to_string().as_bytes())
        .unwrap();
    offline_chatgpt(temporary)
}

fn chatgpt_list(
    subject: &str,
    models: Vec<cookie_agent_models::chatgpt::ChatGptModel>,
) -> cookie_agent_models::chatgpt::ChatGptModelList {
    cookie_agent_models::chatgpt::ChatGptModelList {
        subject: subject.to_owned(),
        models,
    }
}

fn chatgpt_model(slug: &str, priority: i64) -> cookie_agent_models::chatgpt::ChatGptModel {
    cookie_agent_models::chatgpt::ChatGptModel {
        slug: slug.to_owned(),
        display_name: slug.to_uppercase(),
        description: String::new(),
        context_window: Some(272_000),
        input_modalities: vec!["text".to_owned(), "image".to_owned()],
        efforts: vec!["low".to_owned(), "high".to_owned()],
        priority: Some(priority),
    }
}

#[test]
fn the_built_in_chatgpt_provider_lists_its_plan_and_compiles_once_signed_in() {
    let temporary = TempDir::new().unwrap();
    let provider = ProviderId::new("chatgpt").unwrap();
    let luna = ModelKey::new(
        provider.clone(),
        ProviderModelId::new("gpt-6-luna").unwrap(),
    )
    .unwrap();
    let sol = ModelKey::new(
        provider.clone(),
        ProviderModelId::new("gpt-6.1-sol").unwrap(),
    )
    .unwrap();
    let credentials = signed_in_chatgpt(&temporary, "user-123");
    // Start from a cache written before projection knew to filter these labels.
    let mut cached_luna = chatgpt_model("gpt-6-luna", 5);
    cached_luna.efforts = ["high", "persistent", "low", "high", "ultra"]
        .map(str::to_owned)
        .into();
    let mut cached_sol = chatgpt_model("gpt-6.1-sol", 1);
    cached_sol.efforts = ["persistent", "future"].map(str::to_owned).into();
    let cached = vec![cached_sol, cached_luna];
    let cache = serde_json::json!({"subject": "user-123", "fetched_at": 0, "models": &cached});
    cookie_agent_models::secure_store::SecureDirectory::open_in(temporary.path(), "chatgpt")
        .unwrap()
        .lock("chatgpt-models.lock")
        .unwrap()
        .atomic_replace("chatgpt-models.json", cache.to_string().as_bytes())
        .unwrap();
    let models = credentials.cached_models();
    assert_eq!(models, cached);
    let manager = ModelManager::new_with_chatgpt(
        BTreeMap::new(),
        BTreeMap::new(),
        catalog(),
        store(&temporary),
        Some(cookie_agent_models::manager::ChatGptManagerInputs {
            credentials,
            models,
        }),
    )
    .unwrap();
    let runtime = manager.current();
    let state = runtime
        .providers()
        .iter()
        .find(|state| state.id == provider)
        .unwrap();
    assert_eq!(state.display_name, "Codex / ChatGPT");
    assert_eq!(state.effective_auth, EffectiveCredentialSource::Unavailable);
    assert!(runtime.model(&luna).is_none());
    assert!(runtime.model_status(&luna).is_some());

    manager
        .connect(
            ProviderConnectRequest {
                provider_id: provider.clone(),
                expected_catalog_revision: runtime.catalog().revision.clone(),
                setup_values: BTreeMap::new(),
                auth_method: AuthMethodId::new("chatgpt-sign-in-v1").unwrap(),
                auth_values: auth_values(&[("subject", "user-123")]),
                client_connect_id: ClientConnectId::new("chatgpt-sign-in").unwrap(),
            },
            |_, _| Ok(()),
        )
        .unwrap();
    let runtime = manager.current();
    let model = &runtime.model(&luna).unwrap().model;
    assert_eq!(
        model.status,
        cookie_agent_models::compiler::CompiledModelStatus::Available
    );
    assert_eq!(model.adapter, OvenAdapterFamily::OpenaiResponses);
    assert_eq!(model.adapter_id, "oven.openai-compatible.responses.chatgpt");
    assert_eq!(
        model.capabilities.compaction,
        cookie_agent_models::CompactionCapability::Unsupported
    );
    assert_eq!(
        model.capabilities.deferred_tools,
        cookie_agent_models::DeferredToolsSupport::Native
    );
    assert_eq!(model.capabilities.input_tokens, Some(272_000));
    assert_eq!(
        model
            .variant_order
            .iter()
            .map(|id| id.as_str())
            .collect::<Vec<_>>(),
        ["high", "low"]
    );
    assert_eq!(model.variants.len(), 2);
    for effort in ["high", "low"] {
        let resolved = runtime
            .resolve(&cookie_agent_identity::ModelSelection {
                model: luna.clone(),
                variant: Some(cookie_agent_identity::VariantId::new(effort).unwrap()),
            })
            .unwrap();
        let request = resolved.prepare_request(oven_sdk::Request::new(vec![]));
        assert_eq!(request.inference.reasoning_effort.as_deref(), Some(effort));
    }
    // The all-unknown model is selectable at base, without a fabricated effort.
    assert!(runtime.model(&sol).unwrap().model.variants.is_empty());
    let base = runtime
        .resolve(&cookie_agent_identity::ModelSelection {
            model: sol.clone(),
            variant: None,
        })
        .unwrap();
    let request = base.prepare_request(oven_sdk::Request::new(vec![]));
    assert!(request.inference.reasoning_effort.is_none());

    // Token sharing compacts in the stream: the request carries the threshold.
    let resolved = runtime
        .resolve(&cookie_agent_identity::ModelSelection {
            model: luna.clone(),
            variant: None,
        })
        .unwrap();
    assert!(resolved.compacts_in_stream());
    let request = resolved.with_compact_threshold(oven_sdk::Request::new(vec![]), 190_400);
    assert_eq!(
        request.provider_options["openai"]["responses"]["compact_threshold"],
        190_400
    );

    // A list fetched for another account, which signed out meanwhile, is
    // dropped.
    assert!(
        manager
            .replace_chatgpt_models(
                chatgpt_list("user-456", vec![chatgpt_model("gpt-6.1-sol", 1)]),
                |_| Ok(()),
            )
            .unwrap()
            .is_none()
    );
    let replaced = manager
        .replace_chatgpt_models(
            chatgpt_list(
                "user-123",
                vec![
                    chatgpt_model("gpt-6.1-sol", 1),
                    chatgpt_model("gpt-6-luna", 5),
                ],
            ),
            |_| Ok(()),
        )
        .unwrap();
    assert!(replaced.is_some());
    let runtime = manager.current();
    assert_eq!(
        runtime
            .models()
            .keys()
            .filter(|key| key.provider_id() == provider)
            .count(),
        2
    );
    assert_eq!(runtime.model(&sol).unwrap().model.variants.len(), 2);
    // The same list changes nothing.
    assert!(
        manager
            .replace_chatgpt_models(
                chatgpt_list(
                    "user-123",
                    vec![
                        chatgpt_model("gpt-6.1-sol", 1),
                        chatgpt_model("gpt-6-luna", 5)
                    ],
                ),
                |_| Ok(()),
            )
            .unwrap()
            .is_none()
    );
}

#[test]
fn without_the_built_in_provider_there_is_no_chatgpt_row_and_its_source_is_refused() {
    let temporary = TempDir::new().unwrap();
    let manager = ModelManager::new(BTreeMap::new(), catalog(), store(&temporary)).unwrap();
    assert!(
        manager
            .current()
            .providers()
            .iter()
            .all(|state| state.id.as_str() != "chatgpt")
    );
    let parse = |id: &str, toml_text: &str| {
        toml::from_str::<ProviderDefinition>(toml_text)
            .unwrap()
            .validate_for(&ProviderId::new(id).unwrap())
    };
    assert!(parse("chatgpt", "source = \"chatgpt\"\n").is_ok());
    assert!(
        parse(
            "chatgpt",
            "source = \"chatgpt\"\n[headers]\nx-extra = \"1\"\n"
        )
        .is_ok()
    );
    assert!(parse("other", "source = \"chatgpt\"\n").is_err());
    assert!(parse("chatgpt", "source = \"models_dev\"\n").is_err());
    for refused in [
        "api_key = \"key\"",
        "base_url = \"https://example.test/v1\"",
        "setup = { region = \"x\" }",
    ] {
        assert!(
            parse("chatgpt", &format!("source = \"chatgpt\"\n{refused}\n")).is_err(),
            "{refused}"
        );
    }
}

#[test]
fn in_stream_compaction_is_an_openai_responses_override() {
    let temporary = TempDir::new().unwrap();
    let openai = ProviderId::new("openai").unwrap();
    let mini = ModelKey::new(openai.clone(), ProviderModelId::new("gpt-5-mini").unwrap()).unwrap();
    let compile = |compaction: &str| {
        let definition = toml::from_str::<ProviderDefinition>(&format!(
            "source = \"models_dev\"\napi_key = \"test-key\"\n[models.\"gpt-5-mini\"]\ncompaction = \"{compaction}\"\n"
        ))
        .unwrap();
        ModelManager::new(
            BTreeMap::from([(openai.clone(), definition)]),
            catalog(),
            store(&temporary),
        )
    };
    let manager = compile("in-stream").unwrap();
    let runtime = manager.current();
    let model = &runtime.model(&mini).unwrap().model;
    assert!(model.in_stream_compaction);
    assert_eq!(
        model.capabilities.compaction,
        cookie_agent_models::CompactionCapability::Unsupported
    );
    assert!(
        runtime
            .resolve(&cookie_agent_identity::ModelSelection {
                model: mini.clone(),
                variant: None,
            })
            .unwrap()
            .compacts_in_stream()
    );
    // A request keeps its pinned turns when it starts at a compaction item;
    // a model that does not compact in the stream sends no such option.
    let selection = cookie_agent_identity::ModelSelection {
        model: mini.clone(),
        variant: None,
    };
    let kept = runtime
        .resolve(&selection)
        .unwrap()
        .with_compaction_kept_turns(oven_sdk::Request::new(Vec::new()), 3);
    assert_eq!(
        kept.provider_options["openai"]["responses"]["compaction_kept_turns"],
        3
    );
    let unsupported = compile("unsupported").unwrap().current();
    assert!(!unsupported.model(&mini).unwrap().model.in_stream_compaction);
    let plain = unsupported
        .resolve(&selection)
        .unwrap()
        .with_compaction_kept_turns(oven_sdk::Request::new(Vec::new()), 3);
    assert!(plain.provider_options.is_empty());
    assert!(
        toml::from_str::<ProviderDefinition>(
            "source = \"models_dev\"\n[models.\"gpt-5-mini\"]\ncompaction = \"in_stream\"\n"
        )
        .is_err()
    );
}
