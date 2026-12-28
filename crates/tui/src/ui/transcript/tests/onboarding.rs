//! Onboarding: the notice while the daemon is not set up, "Not now", and
//! the `/onboard` panel's steps, model choices, and Finish.

use cookie_agent_client_state::onboarding::{ModelChoice, OnboardingStep};
use cookie_agent_protocol::{OnboardingModelField, OnboardingRequirement};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::ui::app::onboarding::{ModelSlot, OnboardingAction, sample_status};
use crate::ui::app::*;
use crate::ui::slash::SlashCommand;

use super::support::*;

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

async fn pump_until(app: &mut App, done: impl Fn(&App) -> bool) {
    for _ in 0..200 {
        if done(app) {
            return;
        }
        let update =
            tokio::time::timeout(std::time::Duration::from_secs(5), app.rpc_updates_rx.recv())
                .await
                .expect("an update in time")
                .expect("rpc update");
        app.handle_rpc_update(update);
    }
    panic!("condition never held");
}

const GATEWAY_CONFIG: &str = r#"
[providers."custom.gateway"]
source = "custom"
endpoint = "https://example.test/v1"
adaptor = "openai-compatible"
auth = { method = "no-auth-v1", values = {} }

[providers."custom.gateway".models."arbitrary-model"]
display_name = "Arbitrary Model"
capabilities = { input = ["text"], output = ["text"], context_tokens = 8192, output_tokens = 2048, tool_calling = true, parallel_tool_calls = false, structured_output = false, reasoning = false, temperature = false, top_p = false, seed = false, native_replay = "unsupported", media = {} }
"#;

#[tokio::test]
async fn a_daemon_that_is_not_set_up_is_set_up_from_the_panel() {
    let (directory, server) = crate::tests::in_process_server_with_configuration();
    // The daemon's config.toml on disk holds the provider it runs with, as a
    // real daemon's does; onboarding writes and applies that file.
    std::fs::write(
        directory.path().join(".cookie-agent/config.toml"),
        GATEWAY_CONFIG,
    )
    .expect("config.toml");
    let agents = directory.path().join(".cookie-agent/agents");
    std::fs::create_dir_all(&agents).expect("agents");
    std::fs::write(
        agents.join("primary.md"),
        "---\ndescription: Primary\nmode: primary\nmodels: [\"${default_model}\"]\npermissions: {}\n---\nWork.\n",
    )
    .expect("primary.md");
    let client = server.connect_in_process();
    client.handshake().await.expect("handshake");
    let mut app = App::new(client).await.expect("app");
    let _deliveries = app.take_deliveries();

    app.poll_onboarding();
    pump_until(&mut app, |app| app.onboarding.status.is_some()).await;
    let status = app.onboarding.status.clone().expect("status");
    assert_eq!(status.missing, [OnboardingRequirement::DefaultModel]);
    assert!(app.onboarding_notice_visible());
    assert!(rendered_frame(&mut app, 120, 40).contains("Cookie is not set up"));

    // The panel opens on how agents run, neither way being done; the
    // models path is the one chosen. Finish says why it is disabled.
    app.run_command(SlashCommand::Onboard).await;
    assert_eq!(app.modal, Modal::Onboarding);
    assert_eq!(app.onboarding.step, Some(OnboardingStep::Start));
    assert!(rendered_frame(&mut app, 120, 40).contains("[x] 1 Model providers"));
    app.handle_key(key(KeyCode::Right)).await;
    app.handle_key(key(KeyCode::Right)).await;
    assert_eq!(app.onboarding.step, Some(OnboardingStep::DefaultModel));
    assert_eq!(
        app.onboarding_finish_refusal().as_deref(),
        Some("Choose a default model first.")
    );
    let frame = rendered_frame(&mut app, 120, 40);
    assert!(frame.contains("✓ Provider"), "{frame}");
    assert!(frame.contains("· Default model"), "{frame}");

    // Enter hands over to the model picker, which returns to the panel on
    // the next step once a model is chosen.
    app.handle_key(key(KeyCode::Enter)).await;
    assert_eq!(app.modal, Modal::Models);
    assert_eq!(app.onboarding.picking, Some(ModelSlot::Default));
    app.choose_picker_entry(0).await;
    assert_eq!(app.modal, Modal::Onboarding);
    assert_eq!(app.onboarding.step, Some(OnboardingStep::SmallModel));
    assert_eq!(app.onboarding.default_choice.len(), 1);
    // The optional models: the small one is skipped, the utility one set.
    assert_eq!(app.onboarding_finish_refusal(), None);
    app.handle_key(key(KeyCode::Right)).await;
    assert_eq!(app.onboarding.step, Some(OnboardingStep::UtilityModel));
    app.handle_key(key(KeyCode::Enter)).await;
    assert_eq!(app.onboarding.picking, Some(ModelSlot::Utility));
    app.choose_picker_entry(0).await;
    assert_eq!(app.modal, Modal::Onboarding);
    assert_eq!(app.onboarding.utility_choice.len(), 1);
    // Choosing it moved on to the Tools; back on the step, a fallback after
    // it: the same models as the default model, which stays on the step;
    // removing it leaves the first model.
    assert_eq!(app.onboarding.step, Some(OnboardingStep::Tools));
    app.handle_key(key(KeyCode::Left)).await;
    assert_eq!(app.onboarding.step, Some(OnboardingStep::UtilityModel));
    app.handle_key(key(KeyCode::Char('d'))).await;
    assert_eq!(
        app.onboarding.utility_choice.last(),
        Some(&ModelChoice::Field(OnboardingModelField::DefaultModel))
    );
    assert!(
        !app.onboarding_actions()
            .contains(&OnboardingAction::SameAsDefault),
        "the list names the default model once"
    );
    app.handle_key(key(KeyCode::Char('x'))).await;
    assert_eq!(app.onboarding.utility_choice.len(), 1);
    app.handle_key(key(KeyCode::Char('d'))).await;

    app.handle_key(key(KeyCode::Char('f'))).await;
    pump_until(&mut app, |app| app.onboarding.summary.is_some()).await;
    let status = app.onboarding.status.clone().expect("status");
    assert!(status.ready, "{status:?}");
    let summary = app.onboarding.summary.clone().expect("summary");
    assert!(
        summary
            .iter()
            .any(|line| line.starts_with("Set default_model")),
        "{summary:?}"
    );
    assert_eq!(
        status.utility_model.as_ref().map(|list| list[1].field),
        Some(Some(OnboardingModelField::DefaultModel)),
        "{status:?}"
    );
    assert!(!app.onboarding_notice_visible());
    // `primary`, the default agent, runs on the default model now: the
    // summary offers a first session on it.
    app.request_runtime_resync();
    pump_until(&mut app, |app| !app.runtime_resync.in_flight()).await;
    assert!(
        app.onboarding_actions()
            .contains(&OnboardingAction::StartSession)
    );
    app.activate_onboarding_action(OnboardingAction::StartSession);
    assert_eq!(app.modal, Modal::None);
    assert_eq!(
        app.new_session_draft
            .as_ref()
            .map(|draft| draft.agent.as_str()),
        Some("primary")
    );
}

#[tokio::test]
async fn not_now_hides_the_notice_until_what_is_missing_changes() {
    let (_directory, server) = crate::tests::in_process_server_with_configuration();
    let client = server.connect_in_process();
    client.handshake().await.expect("handshake");
    let mut app = App::new(client).await.expect("app");
    let _deliveries = app.take_deliveries();
    let state = tempfile::tempdir().expect("state directory");
    let file = state.path().join("tui-state.json");
    app.onboarding = crate::ui::app::onboarding::OnboardingState::with_state_file(file.clone());

    app.install_onboarding_status(Some(sample_status(&[
        OnboardingRequirement::DefaultModel,
        OnboardingRequirement::DefaultAgent,
    ])));
    assert!(app.onboarding_notice_visible());
    rendered_frame(&mut app, 120, 40);
    let (rect, _) = app
        .hit_map
        .onboarding
        .notice
        .iter()
        .copied()
        .find(|(_, action)| *action == OnboardingAction::NotNow)
        .expect("Not now");
    app.handle_click(rect.x, rect.y).await;
    assert!(!app.onboarding_notice_visible());
    assert!(!rendered_frame(&mut app, 120, 40).contains("Cookie is not set up"));

    // Remembered on this machine.
    let remembered = crate::ui::app::onboarding::OnboardingState::with_state_file(file);
    assert_eq!(
        remembered.not_now,
        Some(vec![
            OnboardingRequirement::DefaultModel,
            OnboardingRequirement::DefaultAgent
        ])
    );

    // Once something else is missing, the notice is offered again.
    app.install_onboarding_status(Some(sample_status(&[OnboardingRequirement::DefaultAgent])));
    assert!(app.onboarding_notice_visible());
    // A ready daemon has no notice.
    app.install_onboarding_status(Some(sample_status(&[])));
    assert!(!app.onboarding_notice_visible());
}

#[tokio::test]
async fn the_model_steps_preselect_the_default_and_the_first_listed_variant() {
    let (_directory, server) = crate::tests::in_process_server_with_configuration();
    let client = server.connect_in_process();
    client.handshake().await.expect("handshake");
    let mut app = App::new(client).await.expect("app");
    let _deliveries = app.take_deliveries();
    let mut model = model_descriptor();
    let variants = ["fast", "medium", "slow"];
    model.variants = variants
        .iter()
        .map(|id| {
            serde_json::from_value(serde_json::json!({
                "id": id, "display_name": id, "origin": "authored"
            }))
            .expect("variant")
        })
        .collect();
    model.variant_order = variants
        .iter()
        .map(|id| cookie_agent_protocol::VariantId::new(*id).expect("variant id"))
        .collect();
    model.default_variant = Some(cookie_agent_protocol::VariantId::new("medium").unwrap());
    let key = model.key.clone();
    app.models = vec![model];
    let variant = |slot| {
        app.onboarding_preferred_variant(slot, &key)
            .map(|variant| variant.to_string())
    };
    assert_eq!(variant(ModelSlot::Default).as_deref(), Some("medium"));
    assert_eq!(variant(ModelSlot::Small).as_deref(), Some("medium"));
    assert_eq!(variant(ModelSlot::Utility).as_deref(), Some("fast"));
}

#[tokio::test]
async fn an_acp_agent_alone_sets_the_daemon_up_from_the_panel() {
    let (directory, server) = crate::tests::in_process_server_with_configuration();
    let client = server.connect_in_process();
    client.handshake().await.expect("handshake");
    let mut app = App::new(client).await.expect("app");
    let _deliveries = app.take_deliveries();
    app.poll_onboarding();
    pump_until(&mut app, |app| app.onboarding.status.is_some()).await;
    app.run_command(SlashCommand::Onboard).await;
    assert_eq!(app.onboarding.step, Some(OnboardingStep::Start));

    // An ACP agent instead of model providers: its steps replace theirs.
    app.handle_key(key(KeyCode::Char('2'))).await;
    app.handle_key(key(KeyCode::Char('1'))).await;
    let paths = app.onboarding.paths();
    assert!(paths.acp && !paths.models);
    assert_eq!(
        app.onboarding_finish_refusal().as_deref(),
        Some("Add an ACP agent first.")
    );
    app.handle_key(key(KeyCode::Right)).await;
    assert_eq!(app.onboarding.step, Some(OnboardingStep::AcpAgent));
    let frame = rendered_frame(&mut app, 120, 40);
    assert!(frame.contains("Another ACP agent"), "{frame}");

    // The daemon has no presets here: another agent's fields, typed in.
    assert!(app.onboarding.other_chosen());
    app.handle_key(key(KeyCode::Char('e'))).await;
    for character in "gemini".chars() {
        app.handle_key(key(KeyCode::Char(character))).await;
    }
    app.handle_key(key(KeyCode::Tab)).await;
    for character in "gemini --acp".chars() {
        app.handle_key(key(KeyCode::Char(character))).await;
    }
    app.handle_key(key(KeyCode::Esc)).await;
    assert_eq!(app.modal, Modal::Onboarding, "Esc leaves the field only");
    app.handle_key(key(KeyCode::Enter)).await;
    pump_until(&mut app, |app| !app.onboarding.running).await;
    let status = app.onboarding.status.clone().expect("status");
    assert!(status.ready, "{status:?}");
    let config =
        std::fs::read_to_string(directory.path().join(".cookie-agent/config.toml")).unwrap();
    assert!(
        config.contains("[runtimes.local.acp.agents.gemini]"),
        "{config}"
    );
    assert_eq!(app.onboarding_finish_refusal(), None);
    app.handle_key(key(KeyCode::Right)).await;
    assert_eq!(app.onboarding.step, Some(OnboardingStep::Tools));
}

/// An app whose daemon has a model for the default one, on the Address
/// step.
async fn address_app() -> (tempfile::TempDir, App) {
    let (directory, server) = crate::tests::in_process_server_with_configuration();
    let config = directory.path().join(".cookie-agent/config.toml");
    std::fs::write(&config, GATEWAY_CONFIG).expect("config.toml");
    let agents = directory.path().join(".cookie-agent/agents");
    std::fs::create_dir_all(&agents).expect("agents");
    std::fs::write(
        agents.join("primary.md"),
        "---\ndescription: Primary\nmode: primary\nmodels: [\"${default_model}\"]\npermissions: {}\n---\nWork.\n",
    )
    .expect("primary.md");
    let client = server.connect_in_process();
    client.handshake().await.expect("handshake");
    let mut app = App::new(client).await.expect("app");
    app.show_connection(ConnectionView {
        page_url: Some("http://127.0.0.1:7419/".into()),
        reached_page: Some("http://127.0.0.1:7419/".into()),
        ..ConnectionView::default()
    });
    app.poll_onboarding();
    pump_until(&mut app, |app| app.onboarding.status.is_some()).await;
    app.run_command(SlashCommand::Onboard).await;
    let model = app.models[0].key.clone();
    app.onboarding.default_choice = vec![ModelChoice::Model {
        model,
        variant: None,
    }];
    app.show_onboarding_step(OnboardingStep::Address);
    (directory, app)
}

async fn type_text(app: &mut App, text: &str) {
    for character in text.chars() {
        app.handle_key(key(KeyCode::Char(character))).await;
    }
}

#[tokio::test]
async fn the_address_step_saves_the_addresses_before_it_finishes() {
    let (directory, mut app) = address_app().await;
    let config = directory.path().join(".cookie-agent/config.toml");
    // Letters and digits go to an address only while it is edited.
    app.handle_key(key(KeyCode::Char('3'))).await;
    app.handle_key(key(KeyCode::Char('e'))).await;
    type_text(&mut app, "not an address 3").await;
    app.handle_key(key(KeyCode::Tab)).await;
    app.handle_paste("https://share.example.com\n");
    app.handle_key(key(KeyCode::Esc)).await;
    assert_eq!(app.modal, Modal::Onboarding, "Esc leaves the field only");
    let frame = rendered_frame(&mut app, 120, 60);
    assert!(frame.contains("not an address 3"), "{frame}");
    assert!(frame.contains("https://share.example.com"), "{frame}");

    // A refused address runs nothing, and leaves the step as it was.
    let before = std::fs::read_to_string(&config).expect("config.toml");
    app.handle_key(key(KeyCode::Char('f'))).await;
    pump_until(&mut app, |app| !app.onboarding.running).await;
    assert!(app.onboarding.error.is_some());
    assert!(app.onboarding.summary.is_none());
    assert_eq!(app.onboarding.step, Some(OnboardingStep::Address));
    assert_eq!(
        std::fs::read_to_string(&config).expect("config.toml"),
        before
    );
    assert!(rendered_frame(&mut app, 120, 60).contains("not an address 3"));

    // The page's address for links too: no address of their own to save.
    app.handle_key(key(KeyCode::Char('s'))).await;
    app.handle_key(key(KeyCode::Char('e'))).await;
    app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL))
        .await;
    type_text(&mut app, "https://cookie.example.com").await;
    app.handle_key(key(KeyCode::Enter)).await;
    app.handle_key(key(KeyCode::Char('f'))).await;
    pump_until(&mut app, |app| app.onboarding.summary.is_some()).await;
    let summary = app.onboarding.summary.clone().expect("summary");
    assert_eq!(
        summary[0], "Set [server] page_url to https://cookie.example.com",
        "{summary:?}"
    );
    let text = std::fs::read_to_string(&config).expect("config.toml");
    assert!(
        text.contains("page_url = \"https://cookie.example.com\""),
        "{text}"
    );
    assert!(!text.contains("[public]"), "{text}");

    // Links follow the saved address, and what the TUI reached without one.
    app.poll_config_status();
    pump_until(&mut app, |app| {
        app.page_url.as_deref() == Some("https://cookie.example.com")
    })
    .await;
    assert!(app.has_address());
    app.run_command(SlashCommand::Onboard).await;
    app.show_onboarding_step(OnboardingStep::Address);
    let frame = rendered_frame(&mut app, 120, 60);
    assert!(frame.contains("(•) 2 My other devices too"), "{frame}");
    app.handle_key(key(KeyCode::Char('1'))).await;
    app.handle_key(key(KeyCode::Char('f'))).await;
    pump_until(&mut app, |app| app.onboarding.summary.is_some()).await;
    app.poll_config_status();
    pump_until(&mut app, |app| {
        app.page_url.as_deref() == Some("http://127.0.0.1:7419/")
    })
    .await;
    assert!(!app.has_address());
}

#[tokio::test]
async fn the_address_step_shows_what_a_check_found_until_the_address_changes() {
    let (_directory, mut app) = address_app().await;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let url = format!("http://{}", listener.local_addr().expect("its address"));
    drop(listener);
    app.handle_key(key(KeyCode::Char('2'))).await;
    assert!(
        !app.onboarding_actions()
            .contains(&OnboardingAction::CheckAddress),
        "no URL to check yet"
    );
    app.handle_key(key(KeyCode::Char('e'))).await;
    type_text(&mut app, &url).await;
    app.handle_key(key(KeyCode::Enter)).await;
    app.handle_key(key(KeyCode::Char('c'))).await;
    assert!(rendered_frame(&mut app, 120, 60).contains("Opening the URL"));
    for _ in 0..200 {
        if rendered_frame(&mut app, 120, 60).contains("Nothing answered there") {
            break;
        }
        let update = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            app.rpc_updates_rx.recv(),
        )
        .await
        .expect("an update in time")
        .expect("rpc update");
        app.handle_rpc_update(update);
    }
    let frame = rendered_frame(&mut app, 120, 60);
    assert!(frame.contains("Nothing answered there"), "{frame}");
    app.handle_key(key(KeyCode::Char('e'))).await;
    app.handle_key(key(KeyCode::Backspace)).await;
    assert!(!rendered_frame(&mut app, 120, 60).contains("Nothing answered there"));
}

#[tokio::test]
async fn a_step_longer_than_the_panel_scrolls_to_its_end() {
    let (_directory, mut app) = address_app().await;
    app.handle_key(key(KeyCode::Char('3'))).await;
    let frame = rendered_frame(&mut app, 80, 24);
    assert!(
        app.hit_map
            .onboarding
            .tabs
            .iter()
            .any(|(_, step)| *step == OnboardingStep::Address),
        "the current step's tab is cut off: {frame}"
    );
    assert!(!frame.contains("Public URL:"), "{frame}");
    for _ in 0..60 {
        app.handle_key(key(KeyCode::Down)).await;
    }
    let frame = rendered_frame(&mut app, 80, 24);
    assert!(frame.contains("Public URL:"), "{frame}");
    // It stopped at the end: one line up shows at once.
    app.handle_key(key(KeyCode::Up)).await;
    assert_ne!(rendered_frame(&mut app, 80, 24), frame);
}

/// Visual preview of the Address step, dumped as `render_preview` dumps a
/// transcript, for `scripts/tui_preview_png.py`:
///
/// ```sh
/// PREVIEW_OUT=/tmp/address.jsonl PREVIEW_KEYS=3 PREVIEW_WIDTH=80 \
///     cargo test -p cookie_agent_tui address_step_preview -- --ignored
/// ```
#[tokio::test]
#[ignore = "manual visual preview"]
async fn address_step_preview() {
    use crate::theme::{ColorLevel, Theme, ThemeKind};
    use ratatui::{Terminal, backend::TestBackend};

    let out = std::env::var("PREVIEW_OUT").expect("PREVIEW_OUT");
    let size = |name: &str, or: u16| {
        std::env::var(name).map_or(or, |value| value.parse().expect("a number"))
    };
    let (_directory, mut app) = address_app().await;
    app.address = Some(Default::default());
    app.theme = Theme::new(
        if std::env::var("PREVIEW_DARK").is_ok() {
            ThemeKind::Dark
        } else {
            ThemeKind::Default
        },
        ColorLevel::TrueColor,
    );
    type_text(&mut app, &std::env::var("PREVIEW_KEYS").unwrap_or_default()).await;
    if let Ok(address) = std::env::var("PREVIEW_PASTE") {
        app.handle_key(key(KeyCode::Char('e'))).await;
        app.handle_paste(&address);
        app.handle_key(key(KeyCode::Enter)).await;
        app.handle_key(key(KeyCode::Char('c'))).await;
        for _ in 0..200 {
            if !rendered_frame(&mut app, 120, 60).contains("Opening the URL") {
                break;
            }
            let update = app.rpc_updates_rx.recv().await.expect("rpc update");
            app.handle_rpc_update(update);
        }
    }
    let mut terminal = Terminal::new(TestBackend::new(
        size("PREVIEW_WIDTH", 120),
        size("PREVIEW_HEIGHT", 44),
    ))
    .unwrap();
    terminal.draw(|frame| app.draw_for_test(frame)).unwrap();
    std::fs::write(out, buffer_dump(terminal.backend().buffer())).unwrap();
}
