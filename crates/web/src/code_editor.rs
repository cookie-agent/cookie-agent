//! The page's code editor (`docs/site/specs/file-browsing.md` section
//! 7.6.1): CodeMirror 6, bundled in `codemirror.min.mjs` with one small
//! wrapper module and imported the first time an editor opens. The page
//! calls only the wrapper's functions, through [`Editor`].

use std::cell::RefCell;

use leptos::{html, prelude::*, task::spawn_local};
use wasm_bindgen::{JsCast as _, JsValue, closure::Closure, prelude::wasm_bindgen};
use wasm_bindgen_futures::JsFuture;

#[wasm_bindgen(inline_js = "
let loading;
export function load_codemirror() {
  if (!loading) {
    loading = import(new URL('codemirror.min.mjs', document.baseURI).href);
    loading.catch(() => { loading = undefined; });
  }
  return loading;
}
")]
extern "C" {
    fn load_codemirror() -> js_sys::Promise;
}

thread_local! {
    static MODULE: RefCell<Option<JsValue>> = const { RefCell::new(None) };
}

/// The wrapper module, imported once.
async fn module() -> Result<JsValue, String> {
    if let Some(module) = MODULE.with(|module| module.borrow().clone()) {
        return Ok(module);
    }
    let module = JsFuture::from(load_codemirror())
        .await
        .map_err(|error| format!("the editor did not load: {error:?}"))?;
    MODULE.with(|kept| *kept.borrow_mut() = Some(module.clone()));
    Ok(module)
}

/// `module[name](arguments…)`.
fn call(module: &JsValue, name: &str, arguments: &[JsValue]) -> Result<JsValue, JsValue> {
    let function: js_sys::Function =
        js_sys::Reflect::get(module, &JsValue::from_str(name))?.dyn_into()?;
    let arguments = arguments.iter().collect::<js_sys::Array>();
    function.apply(&JsValue::NULL, &arguments)
}

/// What an editor opens with.
pub struct EditorOptions {
    /// A file's extension or a language's name; empty for plain text.
    pub language: String,
    pub line_numbers: bool,
    pub read_only: bool,
    /// Shown while it is empty.
    pub placeholder: String,
    /// The page's own font, for a prompt, rather than code's.
    pub prose: bool,
}

/// An editor in an element; dropping it removes it.
pub struct Editor {
    module: JsValue,
    handle: JsValue,
    _on_change: Closure<dyn FnMut(String)>,
    _on_save: Closure<dyn FnMut()>,
}

impl Editor {
    /// Creates an editor in `parent` holding `text`: `on_change` hears each
    /// change's whole text, `on_save` `Ctrl+S`.
    pub async fn create(
        parent: &web_sys::Element,
        text: &str,
        options: EditorOptions,
        on_change: impl FnMut(String) + 'static,
        on_save: impl FnMut() + 'static,
    ) -> Result<Self, String> {
        let module = module().await?;
        let on_change = Closure::<dyn FnMut(String)>::new(on_change);
        let on_save = Closure::<dyn FnMut()>::new(on_save);
        let settings = js_sys::Object::new();
        let set = |key: &str, value: &JsValue| {
            let _ = js_sys::Reflect::set(&settings, &JsValue::from_str(key), value);
        };
        set("language", &JsValue::from_str(&options.language));
        set("lineNumbers", &JsValue::from_bool(options.line_numbers));
        set("readOnly", &JsValue::from_bool(options.read_only));
        set("placeholder", &JsValue::from_str(&options.placeholder));
        set("prose", &JsValue::from_bool(options.prose));
        set("onChange", on_change.as_ref());
        set("onSave", on_save.as_ref());
        let handle = call(
            &module,
            "create",
            &[parent.into(), JsValue::from_str(text), settings.into()],
        )
        .map_err(|error| format!("the editor did not open: {error:?}"))?;
        Ok(Self {
            module,
            handle,
            _on_change: on_change,
            _on_save: on_save,
        })
    }

    pub fn text(&self) -> String {
        call(&self.module, "getText", std::slice::from_ref(&self.handle))
            .ok()
            .and_then(|text| text.as_string())
            .unwrap_or_default()
    }

    /// Replaces the text, keeping the undo history.
    pub fn set_text(&self, text: &str) {
        let _ = call(
            &self.module,
            "setText",
            &[self.handle.clone(), JsValue::from_str(text)],
        );
    }

    pub fn set_language(&self, language: &str) {
        let _ = call(
            &self.module,
            "setLanguage",
            &[self.handle.clone(), JsValue::from_str(language)],
        );
    }

    pub fn set_read_only(&self, read_only: bool) {
        let _ = call(
            &self.module,
            "setReadOnly",
            &[self.handle.clone(), JsValue::from_bool(read_only)],
        );
    }

    pub fn focus(&self) {
        let _ = call(&self.module, "focus", std::slice::from_ref(&self.handle));
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        let _ = call(&self.module, "destroy", std::slice::from_ref(&self.handle));
    }
}

/// The frame an editor fills: the look of the page's text areas.
pub const EDITOR_FRAME: &str = "min-h-[12rem] w-full flex-1 overflow-hidden rounded-lg shadow-[inset_0_0_0_1px_var(--color-line)] focus-within:shadow-[inset_0_0_0_1px_var(--color-accent),0_0_0_3px_var(--color-accent-soft)]";

/// A text area that becomes a code editor once the editor loads: the text
/// area stays, hidden, holding the text as it is typed (with an `input`
/// event for each change), so whatever reads or listens to it by its `id`
/// works on. Until then, or when the editor cannot load, it is the text
/// area. `text` sets the text when it changes from outside.
#[component]
pub fn CodeArea(
    /// The text area's `id`.
    id: &'static str,
    /// The text, and its changes from outside.
    #[prop(into)]
    text: Signal<String>,
    /// Each change's whole text.
    #[prop(optional)]
    on_input: Option<Callback<String>>,
    /// `Ctrl+S` in the editor.
    #[prop(optional)]
    on_save: Option<Callback<()>>,
    /// A file's extension or a language's name.
    #[prop(into, optional)]
    language: String,
    #[prop(optional)] line_numbers: bool,
    /// The text area's look.
    #[prop(into)]
    class: String,
    /// The editor's frame; [`EDITOR_FRAME`] when empty.
    #[prop(into, optional)]
    frame: String,
    #[prop(into, optional)] placeholder: String,
    /// The page's own font, for a prompt.
    #[prop(optional)]
    prose: bool,
    /// Hides the whole of it.
    #[prop(into, optional)]
    hidden: Signal<bool>,
) -> impl IntoView {
    let area = NodeRef::<html::Textarea>::new();
    let host = NodeRef::<html::Div>::new();
    let enhanced = RwSignal::new(false);
    let editor = StoredValue::new_local(None::<Editor>);
    let frame = if frame.is_empty() {
        EDITOR_FRAME.to_owned()
    } else {
        frame
    };
    let shown_placeholder = placeholder.clone();
    Effect::new(move |_| {
        let (Some(area), Some(host)) = (area.get(), host.get()) else {
            return;
        };
        if editor.with_value(Option::is_some) {
            return;
        }
        let language = language.clone();
        let placeholder = shown_placeholder.clone();
        spawn_local(async move {
            let written = area.clone();
            let created = Editor::create(
                &host,
                &area.value(),
                EditorOptions {
                    language,
                    line_numbers,
                    read_only: false,
                    placeholder,
                    prose,
                },
                move |text: String| {
                    written.set_value(&text);
                    // The text area's `input` tells whoever listens,
                    // `on_input` among them.
                    let init = web_sys::EventInit::new();
                    init.set_bubbles(true);
                    if let Ok(event) = web_sys::Event::new_with_event_init_dict("input", &init) {
                        let _ = written.dispatch_event(&event);
                    }
                },
                move || {
                    if let Some(on_save) = on_save {
                        on_save.run(());
                    }
                },
            )
            .await;
            if let Ok(created) = created {
                editor.set_value(Some(created));
                enhanced.set(true);
            }
        });
    });
    // A change from outside reaches the editor.
    Effect::new(move |_| {
        let text = text.get();
        editor.with_value(|editor| {
            if let Some(editor) = editor
                && editor.text() != text
            {
                editor.set_text(&text);
            }
        });
    });
    // Shown again: the text area may have been written meanwhile, as the
    // agent form writes its file.
    Effect::new(move |_| {
        if hidden.get() {
            return;
        }
        let Some(area) = area.get_untracked() else {
            return;
        };
        editor.with_value(|editor| {
            if let Some(editor) = editor
                && editor.text() != area.value()
            {
                editor.set_text(&area.value());
            }
        });
    });
    on_cleanup(move || {
        editor.try_update_value(|editor| editor.take());
    });
    view! {
        <div class="flex min-h-0 w-full flex-1 flex-col" class:hidden=move || hidden.get() data-code-area=id>
            <textarea
                id=id
                node_ref=area
                class=class
                class:hidden=move || enhanced.get()
                spellcheck="false"
                placeholder=placeholder
                prop:value=move || text.get()
                on:input=move |event| {
                    if let Some(on_input) = on_input {
                        on_input.run(event_target_value(&event));
                    }
                }
            ></textarea>
            <div node_ref=host class=frame class:hidden=move || !enhanced.get() data-code-editor></div>
        </div>
    }
}
