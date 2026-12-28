//! Where the daemon can be reached
//! (`docs/site/specs/onboarding-address.md`): the form onboarding's last
//! step shows, the dialog that opens it where a link is made, and the
//! warning there that leads to it. The words and rules are
//! `cookie_agent_client_state::address`.

use cookie_agent_client_state::address::{
    self as rules, AddressAnswer, AddressField, AddressForm, SavedAddress, Tunnel,
};
use leptos::prelude::*;

use super::{
    BUTTON, ERROR, ICON_BUTTON, NOTE, PRIMARY, ROW,
    manage::FIELD,
    webhook_form::{SEGMENT, SEGMENTS},
};
use crate::{icons::Glyph, modal::modal, workspace::Workspace};

const LABEL: &str = "text-[0.8125rem] font-medium text-fg-2";

/// What a check of one address says.
#[derive(Clone, Debug, PartialEq)]
enum Check {
    Running,
    Done { good: bool, text: String },
}

/// The form while it is open.
#[derive(Clone, Copy)]
pub(super) struct AddressEditor {
    form: RwSignal<AddressForm>,
    /// The user changed it: it no longer follows the daemon.
    touched: RwSignal<bool>,
    page: RwSignal<Option<Check>>,
    public: RwSignal<Option<Check>>,
    tunnel: RwSignal<Tunnel>,
}

impl AddressEditor {
    /// The form as the daemon's address answers it, or at `answer`.
    pub(super) fn new(workspace: Workspace, answer: Option<AddressAnswer>) -> Self {
        let editor = Self {
            form: RwSignal::new(AddressForm::default()),
            touched: RwSignal::new(false),
            page: RwSignal::new(None),
            public: RwSignal::new(None),
            tunnel: RwSignal::new(Tunnel::default()),
        };
        let follow = move || {
            let mut form = AddressForm::new(
                workspace.address.get().unwrap_or_default(),
                Some(&workspace.share_page_base.get()),
            );
            form.answer = answer.unwrap_or(form.answer);
            editor.form.set(form);
        };
        untrack(follow);
        Effect::new(move |_| {
            workspace.address.track();
            workspace.share_page_base.track();
            if !editor.touched.get_untracked() {
                follow();
            }
        });
        editor
    }

    /// What Finish saves; none until the user changes the form, so an address
    /// only filled in is not.
    pub(super) fn to_save(self) -> Option<SavedAddress> {
        let form = self.form.get_untracked();
        Some(form.wanted()).filter(|wanted| self.touched.get_untracked() && *wanted != form.saved)
    }

    fn change(self, change: impl FnOnce(&mut AddressForm)) {
        self.touched.set(true);
        self.form.update(change);
    }

    const fn checked(self, field: AddressField) -> RwSignal<Option<Check>> {
        match field {
            AddressField::Page => self.page,
            AddressField::Public => self.public,
        }
    }

    /// Asks the daemon about `field`'s address; an answer about an address
    /// changed meanwhile is dropped.
    fn check(self, workspace: Workspace, field: AddressField) {
        let Some(asked) = self.form.with_untracked(|form| form.wanted().check(field)) else {
            return;
        };
        let Some(client) = workspace.client() else {
            return;
        };
        let checked = self.checked(field);
        checked.set(Some(Check::Running));
        leptos::task::spawn_local(async move {
            let answer = client.check_address(asked.clone()).await;
            let same = self
                .form
                .try_with_untracked(|form| form.wanted().check(field).as_ref() == Some(&asked));
            if same != Some(true) {
                return;
            }
            let (good, text) = match answer {
                Ok(result) => rules::check_text(field, &asked, &result),
                Err(error) => (false, crate::errors::describe(&error)),
            };
            checked.set(Some(Check::Done { good, text }));
        });
    }
}

/// The question and its answers; `reassurance` follows a check that failed.
pub(super) fn address_form(
    workspace: Workspace,
    editor: AddressEditor,
    reassurance: &'static str,
) -> impl IntoView {
    let form = editor.form;
    let chosen = move |answer| form.with(|form| form.answer == answer);
    let card = move |answer: AddressAnswer| {
        view! {
            <button
                type="button"
                class=ROW
                class:bg-sel=move || chosen(answer)
                role="radio"
                aria-checked=move || chosen(answer).to_string()
                data-address-answer=match answer {
                    AddressAnswer::ThisComputer => "this-computer",
                    AddressAnswer::MyDevices => "my-devices",
                    AddressAnswer::OtherPeople => "other-people",
                }
                on:click=move |_| editor.change(|form| form.answer = answer)
            >
                <span class="flex w-full items-center gap-2">
                    {move || if chosen(answer) {
                        view! { <Glyph icon=icondata::LuCircleDot /> }.into_any()
                    } else {
                        view! { <Glyph icon=icondata::LuCircle /> }.into_any()
                    }}
                    <span class="text-sm font-bold">{answer.label()}</span>
                </span>
                <span class=NOTE>{answer.about()}</span>
            </button>
        }
    };
    let details = "flex flex-col gap-3.5 px-3 pt-1.5 pb-2.5 sm:pl-9";
    view! {
        <div class="flex flex-col gap-2" role="radiogroup" aria-label="Where you open Cookie from" data-address-form>
            {card(AddressAnswer::ThisComputer)}
            {card(AddressAnswer::MyDevices)}
            <Show when=move || chosen(AddressAnswer::MyDevices)>
                <div class=details>{page_field(workspace, editor, reassurance)}</div>
            </Show>
            {card(AddressAnswer::OtherPeople)}
            <Show when=move || chosen(AddressAnswer::OtherPeople)>
                <div class=details>
                    {page_field(workspace, editor, reassurance)}
                    {public_field(workspace, editor, reassurance)}
                </div>
            </Show>
        </div>
    }
}

fn page_field(
    workspace: Workspace,
    editor: AddressEditor,
    reassurance: &'static str,
) -> impl IntoView {
    let form = editor.form;
    view! {
        <div class="flex flex-col gap-2">
            {field(
                workspace,
                editor,
                AddressField::Page,
                Signal::derive(|| rules::PAGE_PLACEHOLDER),
                reassurance,
            )}
            <Show when=move || form.with(|form| form.page_filled)>
                <p class=NOTE data-address-filled>{rules::PAGE_FILLED}</p>
            </Show>
            <Show when=move || form.with(|form| form.page_url.trim().is_empty())>
                <p class=NOTE>{rules::NO_ADDRESS_YET}</p>
                {move || lines(workspace, form.with(AddressForm::serve_command))}
            </Show>
        </div>
    }
}

fn public_field(
    workspace: Workspace,
    editor: AddressEditor,
    reassurance: &'static str,
) -> impl IntoView {
    let form = editor.form;
    let tunnel = editor.tunnel;
    let own = Memo::new(move |_| form.with(|form| form.own_address));
    let listen = Memo::new(move |_| form.with(AddressForm::listen));
    let segment =
        |id: &'static str, label: &'static str, on: Signal<bool>, choose: Callback<()>| {
            view! {
                <button
                    type="button"
                    id=id
                    class=SEGMENT
                    role="radio"
                    aria-checked=move || on.get().to_string()
                    on:click=move |_| choose.run(())
                >
                    {label}
                </button>
            }
        };
    let whose = move |own_address: bool| {
        Callback::new(move |()| {
            editor.public.set(None);
            editor.change(|form| form.own_address = own_address);
        })
    };
    view! {
        <div class="flex flex-col gap-2">
            <span class=LABEL>{rules::PUBLIC_LABEL}</span>
            <div class=SEGMENTS role="radiogroup" aria-label=rules::PUBLIC_LABEL>
                {segment("address-own", rules::OWN_ADDRESS, own.into(), whose(true))}
                {segment("address-same", rules::SAME_ADDRESS, Signal::derive(move || !own.get()), whose(false))}
            </div>
            {move || if own.get() {
                listen
                    .get()
                    .map(|listen| view! { <p class=NOTE>{rules::own_address_note(&listen)}</p> })
                    .into_any()
            } else {
                note_line(false, rules::SAME_WARNING.to_owned()).into_any()
            }}
        </div>
        <Show when=move || own.get()>
            {move || listen.get().map(|listen| view! {
                <div class="flex flex-col gap-2" data-address-tunnel>
                    <span class=LABEL>{rules::TUNNEL_LABEL}</span>
                    <div class=SEGMENTS role="radiogroup" aria-label=rules::TUNNEL_LABEL>
                        {Tunnel::ALL.map(|each| segment(
                            match each {
                                Tunnel::Cloudflared => "address-cloudflared",
                                Tunnel::Funnel => "address-funnel",
                            },
                            each.label(),
                            Signal::derive(move || tunnel.get() == each),
                            Callback::new(move |()| tunnel.set(each)),
                        ))}
                    </div>
                    {move || lines(workspace, tunnel.get().lines(&listen))}
                    {move || tunnel.get().note().map(|note| view! { <p class=NOTE>{note}</p> })}
                </div>
            })}
            {field(
                workspace,
                editor,
                AddressField::Public,
                Signal::derive(move || tunnel.get().placeholder()),
                reassurance,
            )}
        </Show>
    }
}

/// One address, its Check, and what the check found.
fn field(
    workspace: Workspace,
    editor: AddressEditor,
    which: AddressField,
    placeholder: Signal<&'static str>,
    reassurance: &'static str,
) -> impl IntoView {
    let form = editor.form;
    let checked = editor.checked(which);
    let (id, label) = match which {
        AddressField::Page => ("address-page", rules::PAGE_LABEL),
        AddressField::Public => ("address-public", rules::PUBLIC_URL_LABEL),
    };
    let text = move |form: &AddressForm| match which {
        AddressField::Page => form.page_url.clone(),
        AddressField::Public => form.public_url.clone(),
    };
    view! {
        <div class="flex flex-col gap-1">
            <label class=LABEL for=id>{label}</label>
            <div class="flex gap-2">
                <input
                    type="text"
                    inputmode="url"
                    autocapitalize="off"
                    spellcheck="false"
                    id=id
                    class=format!("{FIELD} min-w-0 flex-1")
                    placeholder=move || placeholder.get()
                    prop:value=move || form.with(text)
                    on:input=move |event| {
                        checked.set(None);
                        editor.change(|form| match which {
                            AddressField::Page => {
                                form.page_url = event_target_value(&event);
                                form.page_filled = false;
                            }
                            AddressField::Public => form.public_url = event_target_value(&event),
                        });
                    }
                />
                <button
                    type="button"
                    class=BUTTON
                    data-address-check=id
                    disabled=move || {
                        form.with(|form| text(form).trim().is_empty())
                            || checked.get() == Some(Check::Running)
                    }
                    on:click=move |_| editor.check(workspace, which)
                >
                    "Check"
                </button>
            </div>
            <div role="status" data-address-result=id>
                {move || checked.get().map(|check| match check {
                    Check::Running => view! { <p class=NOTE>"Opening the URL…"</p> }.into_any(),
                    Check::Done { good: true, text } => note_line(true, text).into_any(),
                    Check::Done { good: false, text } => {
                        note_line(false, format!("{text} {reassurance}")).into_any()
                    }
                })}
            </div>
        </div>
    }
}

/// A line that is good news, or a warning.
fn note_line(good: bool, text: String) -> impl IntoView {
    view! {
        <p
            class="flex items-start gap-1.5 pt-1 text-[0.8125rem]"
            class:text-ok=good
            class:text-warn=!good
            data-good=good.to_string()
        >
            {if good {
                view! { <Glyph icon=icondata::LuCircleCheck class="mt-0.5 shrink-0" /> }
            } else {
                view! { <Glyph icon=icondata::LuTriangleAlert class="mt-0.5 shrink-0" /> }
            }}
            <span>{text}</span>
        </p>
    }
}

/// Lines to paste elsewhere, with their Copy.
fn lines(workspace: Workspace, text: String) -> impl IntoView {
    let copied = text.clone();
    view! {
        <div class="flex items-center gap-1 rounded-lg bg-sunken py-1 pr-1 pl-3">
            <pre class="min-w-0 flex-1 overflow-x-auto py-1 font-mono text-xs leading-normal">{text}</pre>
            <button
                type="button"
                class=ICON_BUTTON
                aria-label="Copy"
                title="Copy"
                on:click=move |_| super::webhooks::copy(workspace, "Lines", copied.clone())
            >
                <Glyph icon=icondata::LuCopy />
            </button>
        </div>
    }
}

/// The warning that a link works only where this page does, with the way to
/// change that, which a guest does not have.
pub(super) fn private_warning(
    workspace: Workspace,
    id: &'static str,
    text: &'static str,
) -> impl IntoView {
    view! {
        <div class="flex items-start gap-2 rounded-lg bg-warn-soft px-3 py-2 text-[0.8125rem] text-warn" role="note" id=id>
            <Glyph icon=icondata::LuTriangleAlert class="mt-0.5 shrink-0" />
            <div class="flex min-w-0 flex-col items-start gap-2">
                <p>{text}</p>
                <Show when=move || !workspace.is_guest()>
                    <button
                        type="button"
                        class=BUTTON
                        data-set-up-address
                        on:click=move |_| workspace.address_dialog.set(true)
                    >
                        "Set up URL"
                    </button>
                </Show>
            </div>
        </div>
    }
}

/// The form in a dialog of its own, over whatever asked for it.
#[component]
pub(crate) fn AddressDialog(workspace: Workspace) -> impl IntoView {
    move || {
        workspace
            .address_dialog
            .get()
            .then(|| view! { <AddressDialogBody workspace=workspace /> })
    }
}

#[component]
fn AddressDialogBody(workspace: Workspace) -> impl IntoView {
    let editor = AddressEditor::new(workspace, Some(AddressAnswer::OtherPeople));
    let saving = RwSignal::new(false);
    let error = RwSignal::new(None::<String>);
    let close = move || workspace.address_dialog.set(false);
    let save = move |_| {
        saving.set(true);
        error.set(None);
        let wanted = editor.form.with_untracked(AddressForm::wanted);
        leptos::task::spawn_local(async move {
            match workspace.save_address(wanted).await {
                Ok(lines) => {
                    workspace.status.set(if lines.is_empty() {
                        "Nothing to change.".to_owned()
                    } else {
                        format!("{}.", lines.join(". "))
                    });
                    close();
                }
                Err(reason) => {
                    error.try_set(Some(reason));
                    saving.try_set(false);
                }
            }
        });
    };
    view! {
        <div class="fixed inset-0 z-[75] bg-scrim dark:bg-black/50" on:click=move |_| close()></div>
        <div
            id="address-dialog"
            role="dialog"
            use:modal
            aria-labelledby="address-title"
            class="fixed inset-x-0 bottom-0 z-[80] flex max-h-[90vh] flex-col overflow-hidden rounded-t-xl text-sm sm:inset-x-auto sm:top-1/2 sm:bottom-auto sm:left-1/2 sm:w-[38rem] sm:max-w-[calc(100vw-2rem)] sm:-translate-x-1/2 sm:-translate-y-1/2 sm:rounded-xl bg-raised ring-1 ring-line shadow-menu"
            on:keydown=move |event| {
                if event.key() == "Escape" {
                    close();
                }
            }
        >
            <div class="flex items-center gap-2 px-4 pt-3">
                <Glyph icon=icondata::LuGlobe class="text-accent" />
                <p id="address-title" class="min-w-0 flex-1 font-bold">"Set up URL"</p>
                <button type="button" class=ICON_BUTTON aria-label="Close" id="address-close" on:click=move |_| close()>
                    <Glyph icon=icondata::LuX />
                </button>
            </div>
            <div class="flex min-h-0 flex-1 flex-col gap-2 overflow-y-auto px-4 py-2">
                <p>"Where will you open Cookie from? Its links then work there."</p>
                {address_form(workspace, editor, "You can still save.")}
            </div>
            <div class="flex flex-col gap-2 border-t border-line px-4 py-2 pb-[max(0.5rem,env(safe-area-inset-bottom))]">
                {move || error.get().map(|reason| view! { <p class=ERROR id="address-error">{reason}</p> })}
                <div class="flex justify-end gap-2">
                    <button type="button" class=BUTTON on:click=move |_| close()>"Cancel"</button>
                    <button type="button" id="address-save" class=PRIMARY disabled=move || saving.get() on:click=save>
                        {move || if saving.get() { "Saving…" } else { "Save" }}
                    </button>
                </div>
            </div>
        </div>
    }
}
