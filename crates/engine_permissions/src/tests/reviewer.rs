use std::path::Path;

use cookie_agent_protocol::{
    ApprovalId, PermissionAction, PermissionEffect, PermissionRuleKey, PermissionRuleSource,
    PermissionRuleSuggestion, ReviewerPermissionAttribution, ReviewerPermissionRule, RuntimeId,
    SessionPermissionOverlay, WildcardPattern,
};

use super::{operation, policy, resource};
use crate::{
    PermissionPipeline, PermissionScope, check_reviewer_rule_key, effective_permission_view,
    matching_permission_suggestions,
};

fn key(action: PermissionAction, runtime: Option<&str>, pattern: &str) -> PermissionRuleKey {
    PermissionRuleKey {
        action,
        runtime: runtime.map(|name| RuntimeId::new(name).unwrap()),
        resource: WildcardPattern::new(pattern).unwrap(),
    }
}

fn reviewer(key: PermissionRuleKey) -> ReviewerPermissionRule {
    ReviewerPermissionRule {
        key,
        attribution: ReviewerPermissionAttribution {
            approval_id: ApprovalId::new_v7(),
            reason: "The user asked to read this directory.".into(),
        },
    }
}

#[test]
fn reviewer_promotes_only_the_normal_ask_and_traces_only_the_actual_grant() {
    use PermissionEffect::{Allow, Ask, Deny};
    let read = PermissionAction::READ;
    let policy = policy(vec![
        key(read.clone(), None, "/tmp/private/*").with_effect(Deny),
        key(read.clone(), None, "/tmp/known/*").with_effect(Allow),
        key(read.clone(), None, "/tmp/new/*").with_effect(Ask),
    ]);
    let overlay = SessionPermissionOverlay {
        reviewer_rules: vec![
            reviewer(key(read.clone(), Some("lab"), "/tmp/*")),
            reviewer(key(read.clone(), Some("lab"), "/tmp/private/file")),
            reviewer(key(read.clone(), Some("lab"), "/tmp/new/*")),
        ],
        ..SessionPermissionOverlay::empty()
    };
    let pipeline = PermissionPipeline::default();
    let scope = PermissionScope::runtime("lab", None).with_platform(Some("linux"));
    for (path, effect, granted_by) in [
        ("/tmp/private/file", Deny, None),
        ("/tmp/known/file", Allow, None),
        ("/tmp/new/file", Allow, Some("/tmp/new/*")),
        ("/elsewhere/file", Ask, None),
    ] {
        let operation = operation(vec![resource(read.clone(), path, path.as_bytes())]);
        let labels = [Some(path.into())];
        let baseline = pipeline.decide_operation(&policy, &operation, &labels, scope);
        let decision = pipeline.decide_operation_with_overlay(
            &policy,
            Some(&overlay),
            &operation,
            &labels,
            scope,
        );
        let trace = &decision.evaluations[0].trace;
        assert_eq!(decision.effect, effect, "{path}");
        assert_eq!(trace.effect, effect, "{path}");
        if let Some(pattern) = granted_by {
            assert_eq!(baseline.effect, Ask);
            assert!(trace.precedence_reason.contains("approval agent"));
            let grant = trace.candidates.last().unwrap();
            assert_eq!(grant.source_layer.as_str(), "approval_agent");
            assert_eq!(grant.resource.as_str(), pattern);
        } else {
            assert_eq!(trace, &baseline.evaluations[0].trace);
        }
    }
}

#[test]
fn reviewer_uses_path_variables_but_cannot_grant_on_another_runtime() {
    let read = PermissionAction::READ;
    let message = PermissionAction::MESSAGE;
    let invalid = key(read.clone(), None, "*");
    assert!(check_reviewer_rule_key(&invalid).is_err());
    let overlay = SessionPermissionOverlay {
        reviewer_rules: vec![
            reviewer(invalid),
            reviewer(key(read.clone(), Some("lab"), "${workspace_dir}/reports/*")),
            reviewer(key(read.clone(), Some("lab"), "~/notes/*")),
            reviewer(key(message.clone(), None, "*")),
        ],
        ..SessionPermissionOverlay::empty()
    };
    let policy = policy(Vec::new());
    let scope = PermissionScope::runtime("lab", Some(Path::new("/repo")))
        .with_home(Some("/home/owner"))
        .with_platform(Some("linux"));
    let merged = crate::MergedRules::of(&policy, Some(&overlay), scope.home);
    for (action, path, scope, expected) in [
        (&read, "reports/log.txt", scope, PermissionEffect::Allow),
        (
            &read,
            "/home/owner/notes/file",
            scope,
            PermissionEffect::Allow,
        ),
        (
            &read,
            "/repo/reports/log.txt",
            PermissionScope::BASE,
            PermissionEffect::Ask,
        ),
        (
            &read,
            "/home/owner/notes/file",
            PermissionScope::runtime("other", None).with_home(scope.home),
            PermissionEffect::Ask,
        ),
        (
            &message,
            "child",
            PermissionScope::BASE,
            PermissionEffect::Allow,
        ),
        (&message, "child", scope, PermissionEffect::Ask),
    ] {
        assert_eq!(merged.decide(action, path, scope).0, expected, "{path}");
    }
    assert_eq!(
        merged.decide_name_only(&read, scope).0,
        PermissionEffect::Ask
    );
    assert_eq!(
        merged.decide_name_only(&message, PermissionScope::BASE).0,
        PermissionEffect::Allow
    );
}

#[test]
fn an_unknown_platform_requires_a_grant_under_both_path_readings() {
    let read = PermissionAction::READ;
    let overlay = SessionPermissionOverlay {
        reviewer_rules: vec![reviewer(key(read.clone(), Some("lab"), "/tmp/*"))],
        ..SessionPermissionOverlay::empty()
    };
    let merged = crate::MergedRules::new(&[], Some(&overlay), None);
    let label = r"/etc/x\..\..\tmp\y";
    let scope = PermissionScope::runtime("lab", None);
    assert_eq!(merged.decide(&read, label, scope).0, PermissionEffect::Ask);
    assert_eq!(
        merged
            .decide(&read, label, scope.with_platform(Some("windows")))
            .0,
        PermissionEffect::Allow
    );
}

#[test]
fn a_broader_reviewer_rule_cannot_waive_an_explicit_owner_ask() {
    let read = PermissionAction::READ;
    let overlay = SessionPermissionOverlay {
        rules: vec![
            key(read.clone(), Some("lab"), "~/notes/private/*").with_effect(PermissionEffect::Ask),
        ],
        reviewer_rules: vec![reviewer(key(
            read.clone(),
            Some("lab"),
            "/home/owner/notes/*",
        ))],
        ..SessionPermissionOverlay::empty()
    };
    let scope = PermissionScope::runtime("lab", None).with_home(Some("/home/owner"));
    let merged = crate::MergedRules::new(&[], Some(&overlay), scope.home);
    assert_eq!(
        merged
            .decide(&read, "/home/owner/notes/private/file", scope)
            .0,
        PermissionEffect::Ask
    );
    assert_eq!(
        merged
            .decide(&read, "/home/owner/notes/public/file", scope)
            .0,
        PermissionEffect::Allow
    );
}

#[test]
fn suggestions_are_ranked_for_matching_but_do_not_authorize_or_offer_tools() {
    let read = PermissionAction::READ;
    let broad = key(read.clone(), None, "/tmp/*");
    let narrow = key(read.clone(), Some("lab"), "/tmp/123/*");
    let overlay = SessionPermissionOverlay {
        suggestions: vec![
            PermissionRuleSuggestion {
                key: broad.clone(),
                enabled: true,
            },
            PermissionRuleSuggestion {
                key: narrow.clone(),
                enabled: true,
            },
            PermissionRuleSuggestion {
                key: key(read.clone(), Some("lab"), "/tmp/123/file"),
                enabled: false,
            },
            PermissionRuleSuggestion {
                key: key(read.clone(), Some("other"), "/tmp/123/file"),
                enabled: true,
            },
        ],
        ..SessionPermissionOverlay::empty()
    };
    let path = "/tmp/123/file";
    let scope = PermissionScope::runtime("lab", None);
    assert_eq!(
        matching_permission_suggestions(&overlay.suggestions, &read, Some(path), scope),
        [narrow, broad]
    );
    let policy = policy(Vec::new());
    let merged = crate::MergedRules::of(&policy, Some(&overlay), None);
    assert_eq!(merged.decide(&read, path, scope).0, PermissionEffect::Ask);
    assert_eq!(
        effective_permission_view(&policy, false, &overlay, &[]),
        effective_permission_view(&policy, false, &SessionPermissionOverlay::empty(), &[])
    );
    let deny = [key(read.clone(), None, "*").with_effect(PermissionEffect::Deny)];
    assert!(!crate::tool_visible(
        &deny,
        Some(&overlay),
        &read,
        scope.runtime
    ));
}

#[test]
fn permission_view_preserves_normal_rows_and_reports_reviewer_attribution() {
    let message = PermissionAction::MESSAGE;
    let read = PermissionAction::READ;
    let scoped = key(read.clone(), Some("lab"), "/tmp/*");
    let policy = policy(vec![scoped.with_effect(PermissionEffect::Deny)]);
    let overlay = SessionPermissionOverlay {
        reviewer_rules: vec![reviewer(scoped), reviewer(key(message.clone(), None, "*"))],
        ..SessionPermissionOverlay::empty()
    };
    let view = effective_permission_view(&policy, false, &overlay, &[]);
    let read = view.iter().find(|entry| entry.action == read).unwrap();
    assert_eq!(read.effect, PermissionEffect::Ask);
    assert!(read.reviewer.is_none());
    assert_eq!(read.patterns.len(), 2);
    assert_eq!(read.patterns[0].source, PermissionRuleSource::AgentDocument);
    assert_eq!(read.patterns[0].effect, PermissionEffect::Deny);
    assert_eq!(read.patterns[1].source, PermissionRuleSource::ApprovalAgent);
    assert_eq!(
        read.patterns[1].reviewer.as_ref(),
        Some(&overlay.reviewer_rules[0].attribution)
    );
    let message = view.iter().find(|entry| entry.action == message).unwrap();
    assert_eq!(message.effect, PermissionEffect::Allow);
    assert_eq!(message.source, PermissionRuleSource::ApprovalAgent);
    assert_eq!(
        message.reviewer.as_ref(),
        Some(&overlay.reviewer_rules[1].attribution)
    );
}
