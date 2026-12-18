//! A model's own variants keep the order `config.toml` writes them in.

use std::fs;

use cookie_agent_config::load_from_user_root;
use cookie_agent_models::ProviderDefinition;

fn variants(definition: &ProviderDefinition, model: &str) -> Vec<String> {
    let variants = match definition {
        ProviderDefinition::Custom(provider) => {
            &provider
                .models
                .iter()
                .find(|(id, _)| id.as_str() == model)
                .expect("custom model")
                .1
                .variants
        }
        other => {
            &other
                .managed()
                .expect("managed provider")
                .model_overrides
                .iter()
                .find(|(id, _)| id.as_str() == model)
                .expect("override")
                .1
                .variants
        }
    };
    variants.keys().map(|id| id.as_str().to_owned()).collect()
}

#[test]
fn custom_and_managed_variants_load_in_written_order() {
    let directory = tempfile::tempdir().unwrap();
    fs::write(
        directory.path().join("config.toml"),
        r#"
[providers."custom.test"]
source = "custom"
endpoint = "https://example.invalid/v1"
adaptor = "openai-compatible"
auth = { method = "no-auth-v1", values = {} }

[providers."custom.test".models."m"]
display_name = "M"
capabilities = { input = ["text"], output = ["text"], context_tokens = 4096, output_tokens = 1024, reasoning = true, temperature = true, top_p = true, seed = false, media = {} }

[providers."custom.test".models."m".variants.zeta]
reasoning = { type = "effort", value = "high" }
[providers."custom.test".models."m".variants.alpha]
reasoning = { type = "effort", value = "low" }
[providers."custom.test".models."m".variants.mid]
reasoning = { type = "effort", value = "medium" }

[providers.openai]
source = "models_dev"

[providers.openai.models.gpt-5.variants.zeta]
reasoning = { type = "effort", value = "high" }
[providers.openai.models.gpt-5.variants.alpha]
reasoning = { type = "effort", value = "low" }
"#,
    )
    .unwrap();

    let loaded = load_from_user_root(Some(directory.path())).expect("loads");

    let custom = loaded
        .runtime
        .providers
        .iter()
        .find(|(id, _)| id.as_str() == "custom.test")
        .unwrap()
        .1;
    assert_eq!(variants(custom, "m"), ["zeta", "alpha", "mid"]);
    let managed = loaded
        .runtime
        .providers
        .iter()
        .find(|(id, _)| id.as_str() == "openai")
        .unwrap()
        .1;
    assert_eq!(variants(managed, "gpt-5"), ["zeta", "alpha"]);
}
