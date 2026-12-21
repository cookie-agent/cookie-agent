use std::collections::{BTreeMap, BTreeSet};

use cookie_agent_identity::{
    AuthFieldName, AuthMethodId, ProviderId, ProviderModelId, SetupFieldId,
};
use cookie_agent_models::{
    AuthOverride, BoundedSetupString, HeaderName, ModelsDevProvider, ProviderDefinition,
    SafeSetupValue, SafeStaticHeaderValue, SecretString,
    adapters::OvenAdapterFamily,
    catalog::{
        CatalogInterleaved, CatalogLimits, CatalogModalities, CatalogModelEntry,
        CatalogModelProviderMetadata, CatalogModelRecord, CatalogModelStatus,
        CatalogProviderRecord, CatalogReasoningOption,
    },
    compiler::{CompiledModelStatus, DynamicCompileError, DynamicCompiler},
};

fn record(npm: &str, api: Option<&str>) -> CatalogProviderRecord {
    let model_id = ProviderModelId::new("model/1").unwrap();
    let model = CatalogModelRecord {
        id: model_id.clone(),
        name: "Model".into(),
        description: "Model".into(),
        family: None,
        attachment: true,
        reasoning: true,
        tool_call: true,
        structured_output: Some(true),
        temperature: Some(true),
        open_weights: false,
        status: CatalogModelStatus::Stable,
        release_date: "2026-01-01".into(),
        last_updated: "2026-01-01".into(),
        modalities: CatalogModalities {
            input: vec!["text".into(), "image".into(), "pdf".into()],
            output: vec!["text".into()],
        },
        limits: CatalogLimits {
            context: 100_000,
            input: None,
            output: 10_000,
        },
        shape: None,
        provider: None,
        reasoning_options: Vec::new(),
        cost: None,
        interleaved: Some(CatalogInterleaved::Reasoning),
        canonical_provenance: None,
        dynamically_loaded_tools: None,
    };
    CatalogProviderRecord {
        id: ProviderId::new("example").unwrap(),
        name: "Example".into(),
        environment: vec!["EXAMPLE_API_KEY".into()],
        npm: npm.into(),
        api: api.map(str::to_owned),
        shape: None,
        documentation_url: "https://example.com".into(),
        models: BTreeMap::from([(
            model_id.clone(),
            CatalogModelEntry {
                id: model_id,
                record: Some(model),
                quarantine: None,
            },
        )]),
    }
}

#[test]
fn catalog_reasoning_is_validated_after_variant_disabling_and_replacement() {
    let mut catalog = record("@ai-sdk/openai", None);
    catalog
        .models
        .values_mut()
        .next()
        .unwrap()
        .record
        .as_mut()
        .unwrap()
        .reasoning_options = vec![CatalogReasoningOption::Toggle];
    for endpoint in ["completions", "responses"] {
        for variants in [
            "variants = { on = { enabled = false }, off = { enabled = false } }",
            "variants = { on = { reasoning = { type = \"effort\", value = \"high\" } }, off = { reasoning = { type = \"effort\", value = \"low\" } } }",
        ] {
            let authored: ModelsDevProvider = toml::from_str(&format!("[models.\"model/1\"]\nadaptor_options = {{ request_endpoint = \"{endpoint}\" }}\n{variants}")).unwrap();
            let compiled = DynamicCompiler::default()
                .compile_managed("test", &catalog, Some(&authored))
                .unwrap();
            assert_eq!(compiled.models.len(), 1);
            let model = compiled.models.values().next().unwrap();
            if variants.contains("enabled = false") {
                assert!(model.variants.is_empty());
            } else {
                assert_eq!(model.variants.len(), 2);
                assert!(model.variants.values().all(|variant| matches!(
                    variant.reasoning,
                    Some(cookie_agent_models::ReasoningBehavior::Effort { .. })
                )));
            }
        }
        let authored: ModelsDevProvider = toml::from_str(&format!("[models.\"model/1\"]\nadaptor_options = {{ request_endpoint = \"{endpoint}\" }}\nvariants = {{ off = {{ enabled = false }} }}")).unwrap();
        assert!(matches!(
            DynamicCompiler::default().compile_managed("test", &catalog, Some(&authored)),
            Err(DynamicCompileError::Variant)
        ));
    }
    catalog
        .models
        .values_mut()
        .next()
        .unwrap()
        .record
        .as_mut()
        .unwrap()
        .reasoning_options = vec![CatalogReasoningOption::Effort {
        values: vec![Some("invalid-effort".into())],
    }];
    let authored: ModelsDevProvider =
        toml::from_str("[models.\"model/1\"]\nvariants = { invalid-effort = { enabled = false } }")
            .unwrap();
    assert!(matches!(
        DynamicCompiler::default().compile_managed("test", &catalog, Some(&authored)),
        Err(DynamicCompileError::Variant)
    ));
}

#[test]
fn managed_models_and_variants_are_sparse_and_preserve_catalog_order() {
    let mut catalog = record("@ai-sdk/anthropic", None);
    catalog
        .models
        .values_mut()
        .next()
        .unwrap()
        .record
        .as_mut()
        .unwrap()
        .reasoning_options = vec![CatalogReasoningOption::Effort {
        values: vec![Some("high".into()), Some("low".into())],
    }];
    let mut other = catalog.models.values().next().unwrap().clone();
    other.id = ProviderModelId::new("other").unwrap();
    other.record.as_mut().unwrap().id = other.id.clone();
    catalog.models.insert(other.id.clone(), other);
    let authored: ModelsDevProvider = toml::from_str(
        r#"
[models."model/1"]
generation_options = { temperature = 0.5, stop = ["END"] }
adaptor_options = { beta = ["base"] }
default_variant = "high"
[models."model/1".variants.high]
generation_options = { max_output_tokens = 100, stop = [] }
adaptor_options = { beta = [] }
[models."model/1".variants.new]
reasoning = { type = "toggle", enabled = false }
"#,
    )
    .unwrap();
    let compiled = DynamicCompiler::default()
        .compile_managed("test", &catalog, Some(&authored))
        .unwrap();
    assert_eq!(compiled.models.len(), 2);
    let model = &compiled.models[&ProviderModelId::new("model/1").unwrap()];
    assert_eq!(
        model
            .variant_order
            .iter()
            .map(|id| id.as_str())
            .collect::<Vec<_>>(),
        ["high", "low", "new"]
    );
    let high = &model.variants[&cookie_agent_identity::VariantId::new("high").unwrap()];
    assert_eq!(high.defaults.temperature, model.defaults.temperature);
    assert_eq!(high.defaults.max_output_tokens, Some(100));
    assert!(high.defaults.stop.is_empty() && high.options.beta.is_empty());
    assert!(matches!(
        high.reasoning,
        Some(cookie_agent_models::ReasoningBehavior::Effort { .. })
    ));
    assert_eq!(model.default_variant.as_ref().unwrap().as_str(), "high");
    for variants in ["", "variants = {}"] {
        let authored: ModelsDevProvider =
            toml::from_str(&format!("[models.\"model/1\"]\n{variants}")).unwrap();
        let compiled = DynamicCompiler::default()
            .compile_managed("test", &catalog, Some(&authored))
            .unwrap();
        assert_eq!(
            compiled.models[&ProviderModelId::new("model/1").unwrap()]
                .variants
                .len(),
            2
        );
    }
    let authored: ModelsDevProvider =
        toml::from_str("[models.\"model/1\"]\nenabled = false").unwrap();
    assert_eq!(
        DynamicCompiler::default()
            .compile_managed("test", &catalog, Some(&authored))
            .unwrap()
            .models
            .len(),
        1
    );
    let authored: ModelsDevProvider = toml::from_str("[models.unknown]\nenabled = false").unwrap();
    assert_eq!(
        DynamicCompiler::default()
            .compile_managed("test", &catalog, Some(&authored))
            .unwrap_err(),
        DynamicCompileError::UnknownModelOverride {
            provider: catalog.id.clone(),
            model: ProviderModelId::new("unknown").unwrap(),
        }
    );
}

#[test]
fn absent_catalog_structured_output_defaults_true_and_explicit_false_survives() {
    for declaration in [None, Some(false), Some(true)] {
        let mut catalog = record("@ai-sdk/anthropic", None);
        catalog
            .models
            .values_mut()
            .next()
            .unwrap()
            .record
            .as_mut()
            .unwrap()
            .structured_output = declaration;
        let compiled = DynamicCompiler::default()
            .compile_managed("test", &catalog, None)
            .unwrap();
        let capabilities = &compiled.models.values().next().unwrap().capabilities;
        assert_eq!(capabilities.structured_output, declaration.unwrap_or(true));
        assert!(capabilities.parallel_tool_calls);
    }
}

fn only_model(record: &mut CatalogProviderRecord) -> &mut CatalogModelRecord {
    record
        .models
        .values_mut()
        .next()
        .unwrap()
        .record
        .as_mut()
        .unwrap()
}

fn api_key_provider() -> ModelsDevProvider {
    toml::from_str("api_key = \"secret\"").unwrap()
}

#[test]
fn tool_less_catalog_models_compile_unsupported() {
    for (npm, api) in [
        ("@ai-sdk/perplexity", None),
        ("@ai-sdk/openai-compatible", Some("https://example.com/v1")),
        ("@ai-sdk/openai", None),
        ("@ai-sdk/anthropic", None),
        ("@ai-sdk/google", None),
    ] {
        let mut catalog = record(npm, api);
        only_model(&mut catalog).tool_call = false;
        let compiled = DynamicCompiler::default()
            .compile_managed("test", &catalog, Some(&api_key_provider()))
            .unwrap();
        assert!(compiled.models.is_empty(), "{npm}");
        assert_eq!(compiled.unsupported_models.len(), 1, "{npm}");
        let unsupported = &compiled.unsupported_models[0];
        assert_eq!(
            unsupported.kind,
            cookie_agent_models::compiler::UnsupportedModelKind::Unsupported,
            "{npm}"
        );
        assert_eq!(unsupported.reason, "no tool calling", "{npm}");
    }
}

#[test]
fn claude_on_vertex_is_unsupported_with_an_honest_reason() {
    let vertex_authored = || ModelsDevProvider {
        base_url: None,
        setup: setup(&[("project", "example-project"), ("location", "us-east5")]),
        api_key: None,
        auth_override: Some(auth("oauth-access-token-v1", &[("access_token", "token")])),
        cache: None,
        headers: BTreeMap::new(),
        model_overrides: BTreeMap::new(),
    };
    let native = record("@ai-sdk/google-vertex/anthropic", None);
    let mut nested = record("@ai-sdk/google-vertex", None);
    only_model(&mut nested).provider = Some(CatalogModelProviderMetadata {
        npm: Some("@ai-sdk/google-vertex/anthropic".into()),
        api: None,
        shape: None,
    });
    for catalog in [native, nested] {
        let compiled = DynamicCompiler::family_registry()
            .compile_managed("sha256:test", &catalog, Some(&vertex_authored()))
            .unwrap();
        assert!(compiled.models.is_empty(), "{}", catalog.npm);
        assert_eq!(compiled.unsupported_models.len(), 1);
        assert!(
            compiled.unsupported_models[0]
                .reason
                .starts_with("unsupported_wire: Claude on Vertex AI"),
            "{}",
            compiled.unsupported_models[0].reason
        );
    }
}

#[test]
fn anthropic_auth_follows_the_credential_kind_across_families() {
    let compile = |catalog: &CatalogProviderRecord, authored: ModelsDevProvider| {
        DynamicCompiler::family_registry()
            .compile_managed("sha256:test", catalog, Some(&authored))
            .unwrap()
            .models
            .into_values()
            .next()
            .unwrap()
            .auth
            .method
    };
    let with_override = |method: &str, fields: &[(&str, &str)]| ModelsDevProvider {
        auth_override: Some(auth(method, fields)),
        ..toml::from_str("").unwrap()
    };
    let mut mixed = record("@ai-sdk/openai-compatible", Some("https://example.com/v1"));
    only_model(&mut mixed).provider = Some(CatalogModelProviderMetadata {
        npm: Some("@ai-sdk/anthropic".into()),
        api: Some("https://example.com/anthropic/v1".into()),
        shape: None,
    });
    // API keys of a bearer provider reach its Anthropic models as x-api-key.
    assert_eq!(compile(&mixed, api_key_provider()), "anthropic-api-key-v1");
    assert_eq!(
        compile(
            &mixed,
            with_override("bearer-api-key-v1", &[("api_key", "secret")])
        ),
        "anthropic-api-key-v1"
    );
    // OAuth access tokens stay bearer tokens.
    assert_eq!(
        compile(
            &mixed,
            with_override("oauth-access-token-v1", &[("access_token", "token")])
        ),
        "bearer-api-key-v1"
    );
    // Native Anthropic providers keep the authored method.
    let native = record("@ai-sdk/anthropic", None);
    assert_eq!(compile(&native, api_key_provider()), "anthropic-api-key-v1");
    assert_eq!(
        compile(
            &native,
            with_override("bearer-api-key-v1", &[("api_key", "secret")])
        ),
        "bearer-api-key-v1"
    );
}

#[test]
fn authored_base_url_routes_mixed_provider_models() {
    let compile = |npm: &str, provider_api: &str, model_api: Option<&str>, base_url: &str| {
        let mut catalog = record("@ai-sdk/openai-compatible", Some(provider_api));
        only_model(&mut catalog).provider = Some(CatalogModelProviderMetadata {
            npm: Some(npm.into()),
            api: model_api.map(str::to_owned),
            shape: None,
        });
        let authored: ModelsDevProvider =
            toml::from_str(&format!("base_url = \"{base_url}\"\napi_key = \"secret\"")).unwrap();
        let model = DynamicCompiler::family_registry()
            .compile_managed("sha256:test", &catalog, Some(&authored))
            .unwrap()
            .models
            .into_values()
            .next()
            .unwrap();
        (model.adapter, model.endpoint.unwrap())
    };
    // A gateway base_url (the opencode-go setup) serves every wire itself.
    for (npm, adapter) in [
        ("@ai-sdk/anthropic", OvenAdapterFamily::AnthropicCompatible),
        ("@ai-sdk/openai", OvenAdapterFamily::OpenaiResponses),
    ] {
        assert_eq!(
            compile(
                npm,
                "https://opencode.ai/zen/go/v1",
                None,
                "https://gw.test/v1"
            ),
            (adapter, "https://gw.test/v1".to_owned())
        );
    }
    // Per-model endpoints on the provider's origin keep their path difference.
    assert_eq!(
        compile(
            "@ai-sdk/anthropic",
            "https://zenmux.ai/api/v1",
            Some("https://zenmux.ai/api/anthropic/v1"),
            "https://gw.test/api/v1"
        ),
        (
            OvenAdapterFamily::AnthropicCompatible,
            "https://gw.test/api/anthropic/v1".to_owned()
        )
    );
    assert_eq!(
        compile(
            "@ai-sdk/google",
            "https://api.ofox.ai/v1",
            Some("https://api.ofox.ai/gemini/v1beta"),
            "https://gw.test/v1"
        ),
        (
            OvenAdapterFamily::GoogleGemini,
            "https://gw.test/gemini/v1beta".to_owned()
        )
    );
    // A gateway that does not mirror the provider's layout gets every model.
    assert_eq!(
        compile(
            "@ai-sdk/anthropic",
            "https://zenmux.ai/api/v1",
            Some("https://zenmux.ai/api/anthropic/v1"),
            "https://gw.test/zenmux"
        ),
        (
            OvenAdapterFamily::AnthropicCompatible,
            "https://gw.test/zenmux".to_owned()
        )
    );
}

#[test]
fn only_exact_loopback_hosts_count_as_local() {
    use cookie_agent_models::adapters::is_loopback_url;
    for url in [
        "http://localhost:1234/v1",
        "http://127.0.0.1:11434/v1",
        "http://[::1]:8080/v1",
        "https://localhost/v1",
    ] {
        assert!(is_loopback_url(url), "{url}");
    }
    for url in [
        "http://127.0.0.2/v1",
        "http://localhost.example/v1",
        "http://example.com/v1",
        "ftp://localhost/v1",
    ] {
        assert!(!is_loopback_url(url), "{url}");
    }
    // Managed base_url accepts plain HTTP only on those hosts.
    let catalog = record("@ai-sdk/openai-compatible", Some("https://example.com/v1"));
    let compile = |base_url: &str| {
        let authored: ModelsDevProvider =
            toml::from_str(&format!("base_url = \"{base_url}\"")).unwrap();
        DynamicCompiler::default().compile_managed("test", &catalog, Some(&authored))
    };
    assert!(compile("http://[::1]:8080/v1").is_ok());
    assert!(matches!(
        compile("http://127.0.0.2:8080/v1"),
        Err(DynamicCompileError::Endpoint)
    ));
    assert!(matches!(
        compile("https://gateway.example/v1"),
        Err(DynamicCompileError::BaseUrlWithoutAuth)
    ));
}

fn auth(method: &str, fields: &[(&str, &str)]) -> AuthOverride {
    AuthOverride {
        method: AuthMethodId::new(method).unwrap(),
        values: fields
            .iter()
            .map(|(name, value)| {
                (
                    AuthFieldName::new(*name).unwrap(),
                    SecretString::new(*value).unwrap(),
                )
            })
            .collect(),
    }
}

fn setup(fields: &[(&str, &str)]) -> BTreeMap<SetupFieldId, SafeSetupValue> {
    fields
        .iter()
        .map(|(name, value)| {
            (
                SetupFieldId::new(*name).unwrap(),
                SafeSetupValue::String(BoundedSetupString::new(*value).unwrap()),
            )
        })
        .collect()
}

#[test]
fn derives_capabilities_and_reasoning_field() {
    let compiled = DynamicCompiler::family_registry()
        .compile_managed(
            "sha256:test",
            &record("@ai-sdk/openai-compatible", Some("https://example.com/v1")),
            None,
        )
        .unwrap();
    let model = compiled.models.values().next().unwrap();
    assert!(model.capabilities.tool_calling);
    assert!(model.capabilities.structured_output);
    assert!(model.capabilities.reasoning);
    assert!(model.capabilities.temperature);
    assert_eq!(model.capabilities.context_tokens, 100_000);
    assert_eq!(model.capabilities.output_tokens, 10_000);
    assert_eq!(model.reasoning_field, "reasoning");
    assert!(
        model
            .capabilities
            .media
            .contains_key(&cookie_agent_models::MediaKind::Image)
    );
    assert!(
        model
            .capabilities
            .media
            .contains_key(&cookie_agent_models::MediaKind::Pdf)
    );
}

#[test]
fn projects_catalog_video_input_with_consensus_limits() {
    let mut provider = record("@ai-sdk/google", Some("https://example.com/v1"));
    provider
        .models
        .values_mut()
        .next()
        .unwrap()
        .record
        .as_mut()
        .unwrap()
        .modalities
        .input = vec!["text".into(), "image".into(), "video".into()];
    let compiled = DynamicCompiler::family_registry()
        .compile_managed("sha256:video", &provider, None)
        .unwrap();
    let capabilities = &compiled.models.values().next().unwrap().capabilities;
    assert!(
        capabilities
            .input
            .contains(&cookie_agent_models::Modality::Video)
    );
    let video = &capabilities.media[&cookie_agent_models::MediaKind::Video];
    assert_eq!(video.max_bytes, 25 * 1024 * 1024);
    assert_eq!(video.max_count, 2);
    assert_eq!(
        video
            .mime_types
            .iter()
            .map(|value| value.as_str())
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([
            "video/3gpp",
            "video/avi",
            "video/mov",
            "video/mp4",
            "video/mpeg",
            "video/mpg",
            "video/webm",
            "video/wmv",
            "video/x-flv",
        ])
    );

    for npm in ["@ai-sdk/openai-compatible", "@ai-sdk/anthropic"] {
        let mut provider = record(npm, Some("https://example.com/v1"));
        provider
            .models
            .values_mut()
            .next()
            .unwrap()
            .record
            .as_mut()
            .unwrap()
            .modalities
            .input = vec!["text".into(), "video".into()];
        let compiled = DynamicCompiler::family_registry()
            .compile_managed("sha256:user-turn-video", &provider, None)
            .unwrap();
        let capabilities = &compiled.models.values().next().unwrap().capabilities;
        assert!(
            capabilities
                .input
                .contains(&cookie_agent_models::Modality::Video)
        );
        assert!(
            capabilities
                .media
                .contains_key(&cookie_agent_models::MediaKind::Video)
        );
    }
}

#[test]
fn bedrock_video_projection_matches_pinned_oven_ceiling() {
    let mut provider = record("@ai-sdk/amazon-bedrock", None);
    provider
        .models
        .values_mut()
        .next()
        .unwrap()
        .record
        .as_mut()
        .unwrap()
        .modalities
        .input = vec!["text".into(), "video".into()];
    let compiled = DynamicCompiler::family_registry()
        .compile_managed("sha256:bedrock-video", &provider, None)
        .unwrap();
    let video = &compiled.models.values().next().unwrap().capabilities.media
        [&cookie_agent_models::MediaKind::Video];

    assert_eq!(video.max_bytes, 25 * 1024 * 1024);
    assert_eq!(video.max_count, 1);
    assert_eq!(
        video
            .mime_types
            .iter()
            .map(|value| value.as_str())
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([
            "video/3gpp",
            "video/mp4",
            "video/mpeg",
            "video/mpg",
            "video/quicktime",
            "video/webm",
            "video/wmv",
            "video/x-flv",
            "video/x-matroska",
        ])
    );
}

#[test]
fn non_video_model_behavior_fingerprint_is_stable() {
    let compiled = DynamicCompiler::family_registry()
        .compile_managed(
            "sha256:test",
            &record("@ai-sdk/openai-compatible", Some("https://example.com/v1")),
            None,
        )
        .unwrap();
    assert_eq!(
        compiled
            .models
            .values()
            .next()
            .unwrap()
            .behavior_fingerprint
            .as_str(),
        "43411b6056691537cde2b028eaf93e5da647b23cfecbec2e349c614a43bf64f3"
    );
}

#[test]
fn authored_endpoint_selects_chat() {
    let authored: ModelsDevProvider = toml::from_str(
        r#"
[models."model/1"]
adaptor_options = { request_endpoint = "completions" }
"#,
    )
    .unwrap();
    let compiled = DynamicCompiler::family_registry()
        .compile_managed(
            "sha256:test",
            &record("@ai-sdk/openai", None),
            Some(&authored),
        )
        .unwrap();
    assert_eq!(
        compiled.models.values().next().unwrap().resolved_shape,
        "chat"
    );
}

#[test]
fn managed_provider_cache_must_match_resolved_adaptor() {
    let authored = ModelsDevProvider {
        base_url: None,
        setup: BTreeMap::new(),
        api_key: None,
        auth_override: None,
        cache: Some(
            serde_json::from_value(serde_json::json!({"system":"1h"})).expect("provider cache"),
        ),
        headers: BTreeMap::new(),
        model_overrides: BTreeMap::new(),
    };
    assert!(matches!(
        DynamicCompiler::family_registry().compile_managed(
            "sha256:test",
            &record("@ai-sdk/openai", None),
            Some(&authored),
        ),
        Err(DynamicCompileError::Cache(_))
    ));
}

#[test]
fn managed_cache_validation_precedes_model_availability_and_resolution_skips() {
    let authored = ModelsDevProvider {
        base_url: None,
        setup: BTreeMap::new(),
        api_key: None,
        auth_override: None,
        cache: Some(
            serde_json::from_value(serde_json::json!({"mode":"implicit"}))
                .expect("provider cache envelope"),
        ),
        headers: BTreeMap::new(),
        model_overrides: BTreeMap::new(),
    };

    let mut absent = record("@ai-sdk/openai", None);
    absent.models.values_mut().next().unwrap().record = None;
    let mut deprecated = record("@ai-sdk/openai", None);
    deprecated
        .models
        .values_mut()
        .next()
        .unwrap()
        .record
        .as_mut()
        .unwrap()
        .status = CatalogModelStatus::Deprecated;
    let mut unresolved = record("@ai-sdk/openai", None);
    unresolved
        .models
        .values_mut()
        .next()
        .unwrap()
        .record
        .as_mut()
        .unwrap()
        .shape = Some("future".into());

    for record in [absent, deprecated, unresolved] {
        let error = DynamicCompiler::family_registry()
            .compile_managed("sha256:test", &record, Some(&authored))
            .unwrap_err()
            .to_string();
        assert!(error.contains("implicit"), "{error}");
        assert!(error.contains("auto"), "{error}");
    }
}

fn compiled_compaction(
    npm: &str,
    provider_id: &str,
    authored: &str,
) -> cookie_agent_models::CompactionCapability {
    let mut provider = record(npm, Some("https://gateway.example/v1"));
    provider.id = ProviderId::new(provider_id).unwrap();
    let authored: ModelsDevProvider = toml::from_str(authored).unwrap();
    DynamicCompiler::family_registry()
        .compile_managed("sha256:test", &provider, Some(&authored))
        .unwrap()
        .models
        .values()
        .next()
        .unwrap()
        .capabilities
        .compaction
}

#[test]
fn responses_models_compact_natively_unless_the_override_opts_out() {
    use cookie_agent_models::CompactionCapability::{Native, Unsupported};
    let responses = |extra: &str| {
        format!(
            "api_key = \"secret\"\n[models.\"model/1\"]\nadaptor_options = {{ request_endpoint = \"responses\" }}\n{extra}"
        )
    };
    for (npm, provider_id, authored, expected) in [
        ("@ai-sdk/openai", "openai", responses(""), Native),
        (
            "@ai-sdk/openai",
            "openai",
            responses("compaction = \"openai-responses-compact\""),
            Native,
        ),
        (
            "@ai-sdk/openai",
            "openai",
            responses("compaction = \"azure-responses-compact\""),
            Native,
        ),
        (
            "@ai-sdk/openai",
            "openai",
            responses("compaction = \"unsupported\""),
            Unsupported,
        ),
        ("@ai-sdk/openai-compatible", "gateway", responses(""), Native),
        (
            "@ai-sdk/openai-compatible",
            "gateway",
            responses("compaction = \"unsupported\""),
            Unsupported,
        ),
        (
            "@ai-sdk/openai-compatible",
            "gateway",
            "api_key = \"secret\"\n[models.\"model/1\"]\nadaptor_options = { request_endpoint = \"completions\" }\ncompaction = \"openai-responses-compact\"\n".to_owned(),
            Unsupported,
        ),
    ] {
        assert_eq!(
            compiled_compaction(npm, provider_id, &authored),
            expected,
            "{npm} {provider_id}: {authored}"
        );
    }
}

#[test]
fn custom_responses_models_compact_natively_unless_declared_unsupported() {
    use cookie_agent_models::CompactionCapability::{Native, Unsupported};
    for (adaptor, endpoint, compaction, expected) in [
        ("openai-compatible", "responses", "", Native),
        (
            "openai-compatible",
            "responses",
            ", compaction = \"unsupported\"",
            Unsupported,
        ),
        ("openai-compatible", "completions", "", Unsupported),
    ] {
        let definition: ProviderDefinition = toml::from_str(&format!(
            r#"source = "custom"
endpoint = "http://127.0.0.1:9/v1"
adaptor = "{adaptor}"
auth = {{ method = "no-auth-v1", values = {{}} }}

[models.test]
display_name = "Test"
adaptor_options = {{ request_endpoint = "{endpoint}" }}
capabilities = {{ input = ["text"], output = ["text"], context_tokens = 4096, output_tokens = 1024, reasoning = false, temperature = true, top_p = true, seed = false, native_replay = "unsupported", media = {{}}{compaction} }}
"#
        ))
        .unwrap();
        let ProviderDefinition::Custom(provider) = definition else {
            unreachable!();
        };
        let compiled = DynamicCompiler::family_registry()
            .compile_custom(&ProviderId::new("custom.test").unwrap(), &provider)
            .unwrap();
        assert_eq!(
            compiled
                .models
                .values()
                .next()
                .unwrap()
                .capabilities
                .compaction,
            expected,
            "{adaptor} {endpoint} {compaction}"
        );
    }
}

#[test]
fn compaction_setting_rejects_the_removed_value() {
    let legacy = toml::from_str::<ModelsDevProvider>(
        r#"[models."model/1"]
compaction = "v1"
"#,
    )
    .expect_err("legacy value must fail");
    assert!(legacy.to_string().contains("removed"), "{legacy}");
    let unknown = toml::from_str::<ModelsDevProvider>(
        r#"[models."model/1"]
compaction = "native"
"#,
    )
    .expect_err("unknown value must fail");
    assert!(unknown.to_string().contains("unsupported"), "{unknown}");
}

#[test]
fn unresolved_placeholder_requires_setup() {
    let compiled = DynamicCompiler::family_registry()
        .compile_managed(
            "sha256:test",
            &record(
                "@ai-sdk/openai-compatible",
                Some("https://${DATABRICKS_HOST}/v1"),
            ),
            None,
        )
        .unwrap();
    assert_eq!(
        compiled.models.values().next().unwrap().status,
        CompiledModelStatus::SetupUnavailable
    );
}

#[test]
fn unknown_nested_family_only_marks_that_model_unsupported() {
    let mut provider = record("@ai-sdk/openai-compatible", Some("https://example.com/v1"));
    provider
        .models
        .values_mut()
        .next()
        .unwrap()
        .record
        .as_mut()
        .unwrap()
        .provider = Some(CatalogModelProviderMetadata {
        npm: Some("unknown-package".into()),
        api: None,
        shape: None,
    });
    let compiled = DynamicCompiler::family_registry()
        .compile_managed("sha256:test", &provider, None)
        .unwrap();
    assert!(compiled.models.is_empty());
    assert_eq!(
        compiled.unsupported_models[0].reason,
        "no_known_protocol_family"
    );
    assert_eq!(
        compiled.unsupported_models[0].kind,
        cookie_agent_models::compiler::UnsupportedModelKind::Unsupported
    );
}

#[test]
fn quarantined_catalog_model_is_recorded_with_its_reason() {
    let mut provider = record("@ai-sdk/openai-compatible", Some("https://example.com/v1"));
    let entry = provider.models.values_mut().next().unwrap();
    entry.record = None;
    entry.quarantine =
        Some(cookie_agent_models::catalog::CatalogQuarantineReason::InvalidCatalogModelRecord);
    let id = entry.id.clone();
    let compiled = DynamicCompiler::family_registry()
        .compile_managed("sha256:test", &provider, None)
        .unwrap();
    assert!(compiled.models.is_empty());
    assert_eq!(
        compiled.unsupported_models,
        [cookie_agent_models::compiler::UnsupportedModel {
            id,
            kind: cookie_agent_models::compiler::UnsupportedModelKind::Quarantined,
            reason: "invalid_catalog_model_record".to_owned(),
        }]
    );
}

#[test]
fn mixed_family_nested_models_map_auth_and_route_adapters() {
    let mut azure = record("@ai-sdk/azure", None);
    azure
        .models
        .values_mut()
        .next()
        .unwrap()
        .record
        .as_mut()
        .unwrap()
        .provider = Some(CatalogModelProviderMetadata {
        npm: Some("@ai-sdk/anthropic".into()),
        api: Some("https://${AZURE_RESOURCE_NAME}.services.ai.azure.com/anthropic/v1".into()),
        shape: None,
    });
    let azure_authored = ModelsDevProvider {
        base_url: None,
        setup: setup(&[("resource_name", "example")]),
        api_key: None,
        auth_override: Some(auth("azure-api-key-v1", &[("api_key", "secret")])),
        cache: None,
        headers: BTreeMap::new(),
        model_overrides: BTreeMap::new(),
    };
    let azure_model = DynamicCompiler::family_registry()
        .compile_managed("sha256:test", &azure, Some(&azure_authored))
        .unwrap()
        .models
        .into_values()
        .next()
        .unwrap();
    assert_eq!(azure_model.adapter, OvenAdapterFamily::AnthropicCompatible);
    assert_eq!(azure_model.auth.method, "anthropic-api-key-v1");
    assert_eq!(azure_model.effective_npm, "@ai-sdk/anthropic");

    let mut vertex = record("@ai-sdk/google-vertex", None);
    vertex.models.values_mut().next().unwrap().record.as_mut().unwrap().provider = Some(
        CatalogModelProviderMetadata {
            npm: Some("@ai-sdk/openai-compatible".into()),
            api: Some("https://${GOOGLE_VERTEX_ENDPOINT}/v1/projects/${GOOGLE_VERTEX_PROJECT}/locations/${GOOGLE_VERTEX_LOCATION}/endpoints/openapi".into()),
            shape: None,
        },
    );
    let vertex_authored = ModelsDevProvider {
        base_url: None,
        setup: setup(&[
            ("endpoint", "us-central1-aiplatform.googleapis.com"),
            ("project", "example-project"),
            ("location", "us-central1"),
        ]),
        api_key: None,
        auth_override: Some(auth("oauth-access-token-v1", &[("access_token", "token")])),
        cache: None,
        headers: BTreeMap::new(),
        model_overrides: BTreeMap::new(),
    };
    let vertex_model = DynamicCompiler::family_registry()
        .compile_managed("sha256:test", &vertex, Some(&vertex_authored))
        .unwrap()
        .models
        .into_values()
        .next()
        .unwrap();
    assert_eq!(vertex_model.adapter, OvenAdapterFamily::OpenaiCompatible);
    assert_eq!(vertex_model.auth.method, "bearer-api-key-v1");

    let mut bedrock = record("@ai-sdk/amazon-bedrock", None);
    bedrock
        .models
        .values_mut()
        .next()
        .unwrap()
        .record
        .as_mut()
        .unwrap()
        .provider = Some(CatalogModelProviderMetadata {
        npm: Some("@ai-sdk/amazon-bedrock/mantle".into()),
        api: Some("https://bedrock-mantle.${AWS_REGION}.api.aws/openai/v1".into()),
        shape: Some("responses".into()),
    });
    let bedrock_authored = ModelsDevProvider {
        base_url: None,
        setup: setup(&[("region", "us-east-1")]),
        api_key: None,
        auth_override: Some(auth("bearer-api-key-v1", &[("api_key", "bedrock-key")])),
        cache: None,
        headers: BTreeMap::new(),
        model_overrides: BTreeMap::new(),
    };
    let bedrock_model = DynamicCompiler::family_registry()
        .compile_managed("sha256:test", &bedrock, Some(&bedrock_authored))
        .unwrap()
        .models
        .into_values()
        .next()
        .unwrap();
    assert_eq!(bedrock_model.adapter, OvenAdapterFamily::OpenaiResponses);
    assert_eq!(bedrock_model.resolved_shape, "responses");
    assert_eq!(bedrock_model.effective_npm, "@ai-sdk/amazon-bedrock/mantle");
    assert_eq!(bedrock_model.auth.method, "bearer-api-key-v1");
}

#[test]
fn anthropic_compatible_and_bedrock_accept_toggle_and_budget_variants() {
    for npm in ["@ai-sdk/anthropic", "@ai-sdk/amazon-bedrock"] {
        let mut provider = record(npm, None);
        let model = provider
            .models
            .values_mut()
            .next()
            .unwrap()
            .record
            .as_mut()
            .unwrap();
        // Budgets need output room beyond the default output reservation.
        model.limits.output = 32_000;
        model.reasoning_options = vec![
            CatalogReasoningOption::Toggle,
            CatalogReasoningOption::BudgetTokens {
                min: Some(1024),
                max: Some(4096),
            },
        ];
        let compiled = DynamicCompiler::family_registry()
            .compile_managed("sha256:test", &provider, None)
            .unwrap();
        assert!(compiled.unsupported_models.is_empty());
        let model = compiled.models.values().next().unwrap();
        assert_eq!(
            model
                .variant_order
                .iter()
                .map(|id| id.as_str())
                .collect::<Vec<_>>(),
            ["off", "high", "max"]
        );
    }
}

#[test]
fn managed_effort_variant_order_preserves_catalog_value_order() {
    let mut provider = record("@ai-sdk/anthropic", None);
    provider
        .models
        .values_mut()
        .next()
        .unwrap()
        .record
        .as_mut()
        .unwrap()
        .reasoning_options = vec![CatalogReasoningOption::Effort {
        values: vec![Some("low".into()), Some("high".into()), Some("max".into())],
    }];

    let compiled = DynamicCompiler::family_registry()
        .compile_managed("sha256:test", &provider, None)
        .unwrap();
    let order = &compiled.models.values().next().unwrap().variant_order;

    assert_eq!(
        order.iter().map(|id| id.as_str()).collect::<Vec<_>>(),
        ["low", "high", "max"]
    );
}

#[test]
fn openai_compatible_mixed_reasoning_options_keep_effort_variants() {
    let mut provider = record("@ai-sdk/openai-compatible", Some("https://example.com/v1"));
    provider
        .models
        .values_mut()
        .next()
        .unwrap()
        .record
        .as_mut()
        .unwrap()
        .reasoning_options = vec![
        CatalogReasoningOption::Toggle,
        CatalogReasoningOption::Effort {
            values: vec![Some("low".into()), Some("high".into()), Some("max".into())],
        },
    ];

    let compiled = DynamicCompiler::family_registry()
        .compile_managed("sha256:test", &provider, None)
        .unwrap();
    let model = compiled.models.values().next().unwrap();
    assert_eq!(
        model
            .variant_order
            .iter()
            .map(|id| id.as_str())
            .collect::<Vec<_>>(),
        ["low", "high", "max"]
    );
    assert!(!model.variants.keys().any(|id| id.as_str() == "off"));
}

#[test]
fn managed_toggle_only_preserves_on_but_toggle_with_effort_suppresses_it() {
    let mut provider = record("@ai-sdk/anthropic", None);
    provider
        .models
        .values_mut()
        .next()
        .unwrap()
        .record
        .as_mut()
        .unwrap()
        .reasoning_options = vec![CatalogReasoningOption::Toggle];
    let toggle = DynamicCompiler::family_registry()
        .compile_managed("sha256:test", &provider, None)
        .unwrap();
    assert_eq!(
        toggle
            .models
            .values()
            .next()
            .unwrap()
            .variant_order
            .iter()
            .map(|id| id.as_str())
            .collect::<Vec<_>>(),
        ["off", "on"]
    );

    provider
        .models
        .values_mut()
        .next()
        .unwrap()
        .record
        .as_mut()
        .unwrap()
        .reasoning_options
        .push(CatalogReasoningOption::Effort {
            values: vec![Some("low".into()), Some("high".into())],
        });
    let mixed = DynamicCompiler::family_registry()
        .compile_managed("sha256:test", &provider, None)
        .unwrap();
    assert_eq!(
        mixed
            .models
            .values()
            .next()
            .unwrap()
            .variant_order
            .iter()
            .map(|id| id.as_str())
            .collect::<Vec<_>>(),
        ["off", "low", "high"]
    );
    assert!(
        !mixed
            .models
            .values()
            .next()
            .unwrap()
            .variants
            .keys()
            .any(|id| id.as_str() == "on")
    );
}

#[test]
fn custom_variant_order_uses_written_order() {
    let definition: ProviderDefinition = toml::from_str(
        r#"source = "custom"
endpoint = "http://127.0.0.1:9/v1"
adaptor = "openai-compatible"
auth = { method = "bearer-api-key-v1", values = { api_key = "secret" } }

[models.test]
display_name = "Test"
capabilities = { input = ["text"], output = ["text"], context_tokens = 4096, output_tokens = 1024, tool_calling = true, parallel_tool_calls = false, structured_output = false, reasoning = false, temperature = true, top_p = true, seed = false, native_replay = "unsupported", media = {} }
variants = { zeta = { }, alpha = { } }
"#,
    )
    .unwrap();
    let ProviderDefinition::Custom(provider) = definition else {
        unreachable!();
    };
    let compiled = DynamicCompiler::family_registry()
        .compile_custom(&ProviderId::new("custom.test").unwrap(), &provider)
        .unwrap();

    assert_eq!(
        compiled
            .models
            .values()
            .next()
            .unwrap()
            .variant_order
            .iter()
            .map(|id| id.as_str())
            .collect::<Vec<_>>(),
        ["zeta", "alpha"]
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
fn headers_merge_case_insensitively_with_variant_precedence_and_deletion() {
    let definition: ProviderDefinition = toml::from_str(
        r#"source = "custom"
endpoint = "http://127.0.0.1:9/v1"
adaptor = "openai-compatible"
auth = { method = "no-auth-v1", values = {} }
headers = { X-Level = "provider", X-Delete = "" }

[models.test]
display_name = "Test"
capabilities = { input = ["text"], output = ["text"], context_tokens = 4096, output_tokens = 1024, tool_calling = true, parallel_tool_calls = false, structured_output = false, reasoning = false, temperature = true, top_p = true, seed = false, native_replay = "unsupported", media = {} }
headers = { x-LEVEL = "model", x-provider-only = "model" }
variants = { fast = { headers = { X-Level = "variant", X-Keep = "" } } }
"#,
    )
    .unwrap();
    let ProviderDefinition::Custom(provider) = definition else {
        unreachable!();
    };
    let global = header_map(&[
        ("x-level", "global"),
        ("x-delete", "global"),
        ("x-keep", "global"),
    ]);
    let compiled = DynamicCompiler::family_registry()
        .compile_custom_with_headers(&ProviderId::new("custom.test").unwrap(), &provider, &global)
        .unwrap();
    let model = &compiled.models[&ProviderModelId::new("test").unwrap()];
    assert_eq!(
        model.headers[&HeaderName::new("X-Level").unwrap()].as_str(),
        "model"
    );
    assert!(
        !model
            .headers
            .contains_key(&HeaderName::new("x-delete").unwrap())
    );
    assert_eq!(
        model.variants[&cookie_agent_identity::VariantId::new("fast").unwrap()].headers
            [&HeaderName::new("x-level").unwrap()]
            .as_str(),
        "variant"
    );
    assert!(
        !model.variants[&cookie_agent_identity::VariantId::new("fast").unwrap()]
            .headers
            .contains_key(&HeaderName::new("x-keep").unwrap())
    );
}

#[test]
fn auth_headers_are_allowed_while_transport_and_protocol_headers_are_rejected() {
    let definition: ProviderDefinition = toml::from_str(
        r#"source = "custom"
endpoint = "http://127.0.0.1:9/v1"
adaptor = "openai-compatible"
auth = { method = "bearer-api-key-v1", values = { api_key = "typed" } }
headers = { Authorization = "Bearer configured", Cookie = "route=one", user-agent = "custom" }
[models.test]
display_name = "Test"
capabilities = { input = ["text"], output = ["text"], context_tokens = 4096, output_tokens = 1024, tool_calling = true, parallel_tool_calls = false, structured_output = false, reasoning = false, temperature = true, top_p = true, seed = false, native_replay = "unsupported", media = {} }
"#,
    )
    .unwrap();
    assert!(
        definition
            .validate_for(&ProviderId::new("custom.test").unwrap())
            .is_ok()
    );

    for forbidden in ["host", "content-type", "anthropic-beta", "x-amz-date"] {
        let global = header_map(&[(forbidden, "value")]);
        let ProviderDefinition::Custom(provider) = &definition else {
            unreachable!();
        };
        assert!(matches!(
            DynamicCompiler::family_registry().compile_custom_with_headers(
                &ProviderId::new("custom.test").unwrap(),
                provider,
                &global,
            ),
            Err(DynamicCompileError::StaticHeaders(_))
        ));
    }
}

#[test]
fn managed_provider_accepts_auth_owned_and_user_agent_headers() {
    let authored = ModelsDevProvider {
        base_url: None,
        setup: BTreeMap::new(),
        api_key: Some(SecretString::new("typed-secret").unwrap()),
        auth_override: None,
        cache: None,
        headers: header_map(&[
            ("authorization", "Bearer configured"),
            ("user-agent", "managed-client"),
        ]),
        model_overrides: BTreeMap::new(),
    };
    assert!(
        ProviderDefinition::ModelsDev(authored.clone())
            .validate_for(&ProviderId::new("openai").unwrap())
            .is_ok()
    );
    let compiled = DynamicCompiler::family_registry()
        .compile_managed(
            "sha256:test",
            &record("@ai-sdk/openai", None),
            Some(&authored),
        )
        .unwrap();
    let model = compiled.models.values().next().unwrap();
    assert_eq!(
        model.headers[&HeaderName::new("authorization").unwrap()].as_str(),
        "Bearer configured"
    );
}

#[test]
fn merged_header_count_is_bounded() {
    let definition: ProviderDefinition = toml::from_str(
        r#"source = "custom"
endpoint = "http://127.0.0.1:9/v1"
adaptor = "openai-compatible"
auth = { method = "no-auth-v1", values = {} }
[models.test]
display_name = "Test"
capabilities = { input = ["text"], output = ["text"], context_tokens = 4096, output_tokens = 1024, tool_calling = true, parallel_tool_calls = false, structured_output = false, reasoning = false, temperature = true, top_p = true, seed = false, native_replay = "unsupported", media = {} }
"#,
    )
    .unwrap();
    let ProviderDefinition::Custom(mut provider) = definition else {
        unreachable!();
    };
    let global = (0..40)
        .map(|index| {
            (
                HeaderName::new(format!("x-global-{index}")).unwrap(),
                SafeStaticHeaderValue::new("value").unwrap(),
            )
        })
        .collect();
    provider.headers = (0..30)
        .map(|index| {
            (
                HeaderName::new(format!("x-provider-{index}")).unwrap(),
                SafeStaticHeaderValue::new("value").unwrap(),
            )
        })
        .collect();
    assert!(matches!(
        DynamicCompiler::family_registry().compile_custom_with_headers(
            &ProviderId::new("custom.test").unwrap(),
            &provider,
            &global,
        ),
        Err(DynamicCompileError::StaticHeaders(_))
    ));
}

#[test]
fn header_fingerprints_use_templates_not_environment_values() {
    let definition: ProviderDefinition = toml::from_str(
        r#"source = "custom"
endpoint = "http://127.0.0.1:9/v1"
adaptor = "openai-compatible"
auth = { method = "no-auth-v1", values = {} }
headers = { x-env = "${env:COOKIE_AGENT_FINGERPRINT_TEST:-fallback}" }
[models.test]
display_name = "Test"
capabilities = { input = ["text"], output = ["text"], context_tokens = 4096, output_tokens = 1024, tool_calling = true, parallel_tool_calls = false, structured_output = false, reasoning = false, temperature = true, top_p = true, seed = false, native_replay = "unsupported", media = {} }
"#,
    )
    .unwrap();
    let ProviderDefinition::Custom(provider) = definition else {
        unreachable!();
    };
    unsafe { std::env::set_var("COOKIE_AGENT_FINGERPRINT_TEST", "first") };
    let first = DynamicCompiler::family_registry()
        .compile_custom(&ProviderId::new("custom.test").unwrap(), &provider)
        .unwrap();
    unsafe { std::env::set_var("COOKIE_AGENT_FINGERPRINT_TEST", "second") };
    let second = DynamicCompiler::family_registry()
        .compile_custom(&ProviderId::new("custom.test").unwrap(), &provider)
        .unwrap();
    unsafe { std::env::remove_var("COOKIE_AGENT_FINGERPRINT_TEST") };
    assert_eq!(first.fingerprint, second.fingerprint);
    assert_eq!(
        first.models[&ProviderModelId::new("test").unwrap()].behavior_fingerprint,
        second.models[&ProviderModelId::new("test").unwrap()].behavior_fingerprint
    );
}

#[test]
fn managed_anthropic_has_no_sampling_and_rejects_authored_sampling() {
    let mut catalog = record("@ai-sdk/anthropic", None);
    catalog.id = ProviderId::new("anthropic").unwrap();
    let compiled = DynamicCompiler::family_registry()
        .compile_managed("test", &catalog, None)
        .unwrap();
    let capabilities = &compiled.models.values().next().unwrap().capabilities;
    assert!(!capabilities.temperature && !capabilities.top_p);
    for overrides in [
        "generation_options = { temperature = 0.5 }",
        "generation_options = { top_p = 0.9 }",
        "variants = { cool = { generation_options = { temperature = 0.2 } } }",
    ] {
        let authored: ModelsDevProvider =
            toml::from_str(&format!("[models.\"model/1\"]\n{overrides}")).unwrap();
        let error = DynamicCompiler::family_registry()
            .compile_managed("test", &catalog, Some(&authored))
            .unwrap_err();
        assert_eq!(error, DynamicCompileError::AnthropicSampling, "{overrides}");
        assert!(error.to_string().contains("2026-10-21"));
    }

    // Other Anthropic-compatible catalog providers keep 2023-06-01 and sampling.
    let compiled = DynamicCompiler::family_registry()
        .compile_managed(
            "test",
            &record("@ai-sdk/anthropic", Some("https://example.com/v1")),
            None,
        )
        .unwrap();
    assert!(
        compiled
            .models
            .values()
            .next()
            .unwrap()
            .capabilities
            .temperature
    );
}

#[test]
fn custom_first_party_anthropic_rejects_sampling() {
    let definition = |capabilities: &str, extra: &str| {
        let definition: ProviderDefinition = toml::from_str(&format!(
            r#"source = "custom"
endpoint = "http://127.0.0.1:9/v1"
adaptor = "anthropic"
auth = {{ method = "anthropic-api-key-v1", values = {{ api_key = "secret" }} }}

[models.test]
display_name = "Test"
capabilities = {{ input = ["text"], output = ["text"], context_tokens = 4096, output_tokens = 1024, reasoning = false, {capabilities}, seed = false, media = {{}} }}
{extra}
"#
        ))
        .unwrap();
        let ProviderDefinition::Custom(provider) = definition else {
            unreachable!();
        };
        provider
    };
    fn compile(
        provider: &cookie_agent_models::CustomProvider,
    ) -> Result<cookie_agent_models::compiler::CompiledDynamicProvider, DynamicCompileError> {
        DynamicCompiler::family_registry()
            .compile_custom(&ProviderId::new("custom.test").unwrap(), provider)
    }
    for (capabilities, extra) in [
        ("temperature = true, top_p = false", ""),
        ("temperature = false, top_p = true", ""),
        (
            "temperature = false, top_p = false",
            "generation_options = { temperature = 0.5 }",
        ),
        (
            "temperature = false, top_p = false",
            "variants = { cool = { generation_options = { top_p = 0.9 } } }",
        ),
    ] {
        let provider = definition(capabilities, extra);
        assert_eq!(
            compile(&provider).unwrap_err(),
            DynamicCompileError::AnthropicSampling,
            "{capabilities} {extra}"
        );
        assert!(
            ProviderDefinition::Custom(provider)
                .validate_for(&ProviderId::new("custom.test").unwrap())
                .unwrap_err()
                .to_string()
                .contains("anthropic-compatible")
        );
    }
    assert!(compile(&definition("temperature = false, top_p = false", "")).is_ok());
}

fn compiled_deferral(
    npm: &str,
    provider_id: &str,
    api: &str,
    authored: &str,
    dynamically_loaded_tools: Option<bool>,
) -> Result<cookie_agent_models::DeferredToolsSupport, String> {
    let mut provider = record(npm, Some(api));
    provider.id = ProviderId::new(provider_id).unwrap();
    provider
        .models
        .values_mut()
        .next()
        .unwrap()
        .record
        .as_mut()
        .unwrap()
        .dynamically_loaded_tools = dynamically_loaded_tools;
    let authored: ModelsDevProvider = toml::from_str(authored).unwrap();
    DynamicCompiler::family_registry()
        .compile_managed("sha256:test", &provider, Some(&authored))
        .map_err(|error| error.to_string())?
        .models
        .values()
        .next()
        .map(|model| model.capabilities.deferred_tools)
        .ok_or_else(|| "no model compiled".to_owned())
}

#[test]
fn deferral_follows_the_model_its_endpoint_and_its_setting() {
    use cookie_agent_models::DeferredToolsSupport::{Attempted, Native, Unsupported};
    let model = |wire: &str, extra: &str| {
        format!("api_key = \"secret\"\n[models.\"model/1\"]\nmodel_id = \"{wire}\"\n{extra}")
    };
    let anthropic = "https://api.anthropic.com/v1";
    let gateway = "https://llm-gateway.example/v1";
    for (npm, provider_id, api, authored, catalog, expected) in [
        // Claude models Anthropic lists for tool search, on its own endpoint.
        (
            "@ai-sdk/anthropic",
            "anthropic",
            anthropic,
            model("claude-sonnet-5-5", ""),
            None,
            Native,
        ),
        (
            "@ai-sdk/anthropic",
            "anthropic",
            anthropic,
            model("claude-haiku-4-5-20251001", ""),
            None,
            Native,
        ),
        (
            "@ai-sdk/anthropic",
            "anthropic",
            anthropic,
            model("claude-fable-5-1", ""),
            None,
            Native,
        ),
        // An older Claude model, and any Claude model through a gateway, is tried.
        (
            "@ai-sdk/anthropic",
            "anthropic",
            anthropic,
            model("claude-sonnet-4-20250514", ""),
            None,
            Attempted,
        ),
        (
            "@ai-sdk/anthropic",
            "anthropic",
            gateway,
            model("claude-sonnet-5-5", ""),
            None,
            Attempted,
        ),
        (
            "@ai-sdk/anthropic",
            "kimi-for-coding",
            gateway,
            model("kimi-for-coding", ""),
            None,
            Attempted,
        ),
        // A setting wins over the rules.
        (
            "@ai-sdk/anthropic",
            "anthropic",
            gateway,
            model("claude-sonnet-5-5", "deferred_tools = \"native\""),
            None,
            Native,
        ),
        (
            "@ai-sdk/anthropic",
            "anthropic",
            anthropic,
            model("claude-sonnet-5-5", "deferred_tools = \"unsupported\""),
            None,
            Unsupported,
        ),
        // OpenAI's own Responses is verified; a compatible gateway is not.
        (
            "@ai-sdk/openai",
            "openai",
            gateway,
            model(
                "gpt-5.5",
                "adaptor_options = { request_endpoint = \"responses\" }",
            ),
            None,
            Native,
        ),
        (
            "@ai-sdk/openai",
            "openai",
            gateway,
            model(
                "gpt-5.5",
                "adaptor_options = { request_endpoint = \"completions\" }",
            ),
            None,
            Unsupported,
        ),
        (
            "@ai-sdk/openai-compatible",
            "gateway",
            gateway,
            model(
                "model",
                "adaptor_options = { request_endpoint = \"responses\" }",
            ),
            None,
            Unsupported,
        ),
        // Compatible Chat loads only when declared, by setting or by models.dev.
        (
            "@ai-sdk/openai-compatible",
            "gateway",
            gateway,
            model("kimi-k3", ""),
            None,
            Unsupported,
        ),
        (
            "@ai-sdk/openai-compatible",
            "gateway",
            gateway,
            model("kimi-k3", "deferred_tools = \"native\""),
            None,
            Native,
        ),
        (
            "@ai-sdk/openai-compatible",
            "gateway",
            gateway,
            model("kimi-k3", ""),
            Some(true),
            Native,
        ),
        (
            "@ai-sdk/openai-compatible",
            "gateway",
            gateway,
            model("kimi-k3", "deferred_tools = \"unsupported\""),
            Some(true),
            Unsupported,
        ),
    ] {
        assert_eq!(
            compiled_deferral(npm, provider_id, api, &authored, catalog),
            Ok(expected),
            "{npm} {provider_id} {api}: {authored} catalog={catalog:?}"
        );
    }
}

#[test]
fn a_native_setting_on_an_adapter_without_loading_is_a_configuration_error() {
    let authored = "api_key = \"secret\"\n[models.\"model/1\"]\ndeferred_tools = \"native\"\n";
    assert!(
        compiled_deferral(
            "@ai-sdk/google",
            "google",
            "https://generativelanguage.googleapis.com/v1beta",
            authored,
            None
        )
        .is_err()
    );
    // models.dev's flag never breaks a model whose adapter cannot load.
    assert_eq!(
        compiled_deferral(
            "@ai-sdk/google",
            "google",
            "https://generativelanguage.googleapis.com/v1beta",
            "api_key = \"secret\"\n",
            Some(true),
        ),
        Ok(cookie_agent_models::DeferredToolsSupport::Unsupported)
    );
}

#[test]
fn custom_anthropic_models_are_attempted_unless_declared() {
    use cookie_agent_models::DeferredToolsSupport::{Attempted, Native, Unsupported};
    for (adaptor, endpoint, setting, expected) in [
        (
            "anthropic-compatible",
            "http://127.0.0.1:9/v1",
            "",
            Ok(Attempted),
        ),
        (
            "anthropic-compatible",
            "http://127.0.0.1:9/v1",
            ", deferred_tools = \"unsupported\"",
            Ok(Unsupported),
        ),
        (
            "anthropic-compatible",
            "http://127.0.0.1:9/v1",
            ", deferred_tools = \"native\"",
            Ok(Native),
        ),
        (
            "openai-compatible",
            "http://127.0.0.1:9/v1",
            "",
            Ok(Unsupported),
        ),
        (
            "openai-compatible",
            "http://127.0.0.1:9/v1",
            ", deferred_tools = \"native\"",
            Ok(Native),
        ),
    ] {
        let definition: ProviderDefinition = toml::from_str(&format!(
            r#"source = "custom"
endpoint = "{endpoint}"
adaptor = "{adaptor}"
auth = {{ method = "no-auth-v1", values = {{}} }}

[models.test]
display_name = "Test"
capabilities = {{ input = ["text"], output = ["text"], context_tokens = 4096, output_tokens = 1024, reasoning = false, temperature = false, top_p = false, seed = false, native_replay = "unsupported", media = {{}}{setting} }}
"#
        ))
        .unwrap();
        let ProviderDefinition::Custom(provider) = definition else {
            unreachable!();
        };
        let compiled = DynamicCompiler::family_registry()
            .compile_custom(&ProviderId::new("custom.test").unwrap(), &provider)
            .map(|compiled| {
                compiled
                    .models
                    .values()
                    .next()
                    .unwrap()
                    .capabilities
                    .deferred_tools
            })
            .map_err(|_| ());
        assert_eq!(compiled, expected, "{adaptor} {setting}");
    }
}

fn compiled_binding(
    npm: &str,
    provider_id: &str,
    authored: &str,
    reasoning: bool,
) -> Result<cookie_agent_models::ReasoningBinding, String> {
    let mut provider = record(npm, Some("https://llm-gateway.example/v1"));
    provider.id = ProviderId::new(provider_id).unwrap();
    provider
        .models
        .values_mut()
        .next()
        .unwrap()
        .record
        .as_mut()
        .unwrap()
        .reasoning = reasoning;
    let authored: ModelsDevProvider = toml::from_str(authored).unwrap();
    DynamicCompiler::family_registry()
        .compile_managed("sha256:test", &provider, Some(&authored))
        .map_err(|error| error.to_string())?
        .models
        .values()
        .next()
        .map(|model| model.capabilities.reasoning_binding)
        .ok_or_else(|| "no model compiled".to_owned())
}

#[test]
fn a_reasoning_claude_model_binds_its_reasoning_wherever_its_endpoint_is() {
    use cookie_agent_models::ReasoningBinding::{None, Prefix};
    let model = |wire: &str, extra: &str| {
        format!("api_key = \"secret\"\n[models.\"model/1\"]\nmodel_id = \"{wire}\"\n{extra}")
    };
    for (npm, provider_id, authored, reasoning, expected) in [
        // Claude through Anthropic's adapter, here behind a gateway.
        (
            "@ai-sdk/anthropic",
            "anthropic",
            model("claude-sonnet-5-5", ""),
            true,
            Prefix,
        ),
        // No reasoning, nothing to bind.
        (
            "@ai-sdk/anthropic",
            "anthropic",
            model("claude-sonnet-5-5", ""),
            false,
            None,
        ),
        // Other models on Anthropic's adapter and on other adapters do not bind.
        (
            "@ai-sdk/anthropic",
            "kimi-for-coding",
            model("kimi-for-coding", ""),
            true,
            None,
        ),
        (
            "@ai-sdk/openai-compatible",
            "gateway",
            model("claude-sonnet-5-5", ""),
            true,
            None,
        ),
        // A setting wins over the rules.
        (
            "@ai-sdk/anthropic",
            "anthropic",
            model("claude-sonnet-5-5", "reasoning_binding = \"none\""),
            true,
            None,
        ),
        (
            "@ai-sdk/anthropic",
            "kimi-for-coding",
            model("kimi-for-coding", "reasoning_binding = \"prefix\""),
            true,
            Prefix,
        ),
    ] {
        assert_eq!(
            compiled_binding(npm, provider_id, &authored, reasoning),
            Ok(expected),
            "{npm} {provider_id}: {authored} reasoning={reasoning}"
        );
    }
}

#[test]
fn a_custom_model_declares_its_binding_or_takes_the_rules() {
    use cookie_agent_models::ReasoningBinding::{None, Prefix};
    for (adaptor, model_id, setting, expected) in [
        ("anthropic-compatible", "claude-opus-5-5", "", Prefix),
        ("anthropic-compatible", "glm-5", "", None),
        (
            "anthropic-compatible",
            "claude-opus-5-5",
            ", reasoning_binding = \"none\"",
            None,
        ),
        (
            "anthropic-compatible",
            "glm-5",
            ", reasoning_binding = \"prefix\"",
            Prefix,
        ),
    ] {
        let definition: ProviderDefinition = toml::from_str(&format!(
            r#"source = "custom"
endpoint = "http://127.0.0.1:9/v1"
adaptor = "{adaptor}"
auth = {{ method = "no-auth-v1", values = {{}} }}

[models.test]
display_name = "Test"
model_id = "{model_id}"
capabilities = {{ input = ["text"], output = ["text"], context_tokens = 4096, output_tokens = 1024, reasoning = true, temperature = false, top_p = false, seed = false, native_replay = "required", media = {{}}{setting} }}
"#
        ))
        .unwrap();
        let ProviderDefinition::Custom(provider) = definition else {
            unreachable!();
        };
        let compiled = DynamicCompiler::family_registry()
            .compile_custom(&ProviderId::new("custom.test").unwrap(), &provider)
            .map(|compiled| {
                compiled
                    .models
                    .values()
                    .next()
                    .unwrap()
                    .capabilities
                    .reasoning_binding
            })
            .map_err(|error| error.to_string());
        assert_eq!(compiled, Ok(expected), "{adaptor} {model_id} {setting}");
    }
}

#[test]
fn reasoning_binding_rejects_unknown_values() {
    let error = toml::from_str::<ModelsDevProvider>(
        r#"[models."model/1"]
reasoning_binding = "always"
"#,
    )
    .expect_err("only none and prefix are values");
    assert!(error.to_string().contains("unknown variant"), "{error}");
}

#[test]
fn deferred_tools_setting_rejects_unknown_values() {
    let attempted = toml::from_str::<ModelsDevProvider>(
        r#"[models."model/1"]
deferred_tools = "attempted"
"#,
    )
    .expect_err("attempted is never configured");
    assert!(
        attempted.to_string().contains("unknown variant"),
        "{attempted}"
    );
}
