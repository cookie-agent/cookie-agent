//! Markdown to HTML from the shared [`MarkdownDocument`]'s events. Raw HTML
//! in the text is escaped and shown as written, never rendered; links go
//! only where [`super::safe_link`] allows and open in a new tab; images are
//! shown as links, so a page never loads a remote image on its own; code
//! blocks carry their language for the highlighter, and math its TeX for
//! KaTeX ([`crate::math`]), shown as written until it is typeset. A GFM
//! alert (`> [!NOTE]`) shows its kind as a title; a footnote reference and
//! its definition show the footnote's label, since each block renders on
//! its own.

use std::sync::{Arc, OnceLock};

use cookie_agent_client_state::markdown::{MarkdownBlock, MarkdownDocument};
use pulldown_cmark::{BlockQuoteKind, CowStr, Event, Tag, TagEnd};

use super::{escape, safe_link};

/// Where an `<attach …/>` tag of a reply stands in its HTML, which the
/// transcript replaces with the attachment's card, in the tags' order.
pub const ATTACH_MARKER: &str = "<span data-attach-marker></span>";

/// The document as HTML, raw HTML in it shown as text, tags included.
pub fn document_html(document: &MarkdownDocument) -> String {
    document
        .blocks()
        .map(plain_block_html)
        .collect::<Vec<_>>()
        .concat()
}

/// A block's HTML as a document shows it, kept with the block.
#[derive(Default)]
struct PlainHtml(OnceLock<Arc<str>>);

/// A block's HTML as a reply shows it, each attach tag an
/// [`ATTACH_MARKER`], kept with the block: while text may still change it,
/// and once settled, when its code blocks offer a copy button.
#[derive(Default)]
struct ReplyHtml {
    open: OnceLock<Arc<str>>,
    settled: OnceLock<Arc<str>>,
}

fn plain_block_html(block: &MarkdownBlock) -> Arc<str> {
    let slot = block.renderer_cache().get_or_default::<PlainHtml>();
    Arc::clone(slot.0.get_or_init(|| {
        let mut html = String::new();
        push_events(&mut html, block.events().iter().cloned(), false, false);
        Arc::from(html)
    }))
}

/// One block of a reply as HTML, drawn once per block: a block never
/// changes, and a settled one lasts while the text after it streams on.
/// Each `<attach …/>` tag is an [`ATTACH_MARKER`]. A `settled` block, one
/// no text that follows can change, gives each code block a copy button.
pub fn block_html(block: &MarkdownBlock, settled: bool) -> Arc<str> {
    let slot = block.renderer_cache().get_or_default::<ReplyHtml>();
    let html = if settled { &slot.settled } else { &slot.open };
    Arc::clone(html.get_or_init(|| {
        let mut html = String::new();
        push_events(&mut html, block.events().iter().cloned(), true, settled);
        Arc::from(html)
    }))
}

/// What stands around a reply's code block: a box the copy button sits in
/// the corner of, outside the `<pre>`, so it stays put while the code
/// scrolls sideways and is no part of the code's text.
const CODE_OPEN: &str = "<div class=\"code-block\" data-code-block>";

fn code_close() -> String {
    format!(
        "<button type=\"button\" data-action=\"code-copy\" aria-label=\"Copy code\" title=\"Copy code\" class=\"code-copy hit-area inline-flex h-7 w-7 items-center justify-center rounded-md bg-raised text-muted shadow-[0_0_0_1px_var(--color-line)] hover:bg-sunken hover:text-fg active:bg-sunken\">{}</button></div>",
        crate::icons::svg(icondata::LuCopy, "")
    )
}

/// `text`, a whole markdown document, as HTML.
pub fn markdown_html(text: &str) -> String {
    document_html(&MarkdownDocument::new(text.to_owned()).finished())
}

fn push_events<'a>(
    html: &mut String,
    events: impl Iterator<Item = Event<'a>>,
    attach: bool,
    copy: bool,
) {
    let mut link_closers = Vec::new();
    // A reply's attach tags become markers; the rest of its raw HTML, and
    // all of a document's, shows as text.
    let events = events.flat_map(|event| match event {
        Event::Html(raw) | Event::InlineHtml(raw) if attach && raw.contains("<attach") => {
            cookie_agent_protocol::split_attach_tags(&raw)
                .into_iter()
                .map(|piece| match piece {
                    cookie_agent_protocol::HtmlPiece::Text(text) => {
                        Event::Text(CowStr::from(text.to_owned()))
                    }
                    cookie_agent_protocol::HtmlPiece::Tag(_) => {
                        Event::Html(CowStr::from(ATTACH_MARKER))
                    }
                })
                .collect::<Vec<_>>()
        }
        event => vec![event],
    });
    let events = events.map(|event| match event {
        // Raw HTML from the text shows as text.
        Event::Html(raw) | Event::InlineHtml(raw) if raw.as_ref() != ATTACH_MARKER => {
            Event::Text(raw)
        }
        Event::Start(Tag::Link {
            dest_url, title, ..
        }) => {
            let (open, close) = link_tags(&dest_url, &title);
            link_closers.push(close);
            Event::Html(CowStr::from(open))
        }
        Event::Start(Tag::Image {
            dest_url, title, ..
        }) => {
            let (open, close) = link_tags(&dest_url, &title);
            link_closers.push(close);
            Event::Html(CowStr::from(open))
        }
        Event::End(TagEnd::Link | TagEnd::Image) => {
            Event::Html(CowStr::from(link_closers.pop().unwrap_or_default()))
        }
        Event::InlineMath(tex) => Event::Html(CowStr::from(format!(
            "<span class=\"math-inline\" data-math=\"inline\">{}</span>",
            escape(&tex)
        ))),
        Event::DisplayMath(tex) => Event::Html(CowStr::from(format!(
            "<span class=\"math-display\" data-math=\"display\">{}</span>",
            escape(tex.trim())
        ))),
        Event::Start(Tag::BlockQuote(Some(kind))) => {
            let (class, title) = alert(kind);
            Event::Html(CowStr::from(format!(
                "<blockquote class=\"markdown-alert markdown-alert-{class}\"><p class=\"markdown-alert-title\">{title}</p>"
            )))
        }
        Event::End(TagEnd::BlockQuote(Some(_))) => Event::Html(CowStr::from("</blockquote>")),
        Event::FootnoteReference(label) => Event::Html(CowStr::from(format!(
            "<sup class=\"footnote-ref\">{}</sup>",
            escape(&label)
        ))),
        Event::Start(Tag::FootnoteDefinition(label)) => Event::Html(CowStr::from(format!(
            "<div class=\"footnote-def\"><sup class=\"footnote-label\">{}</sup><div>",
            escape(&label)
        ))),
        Event::End(TagEnd::FootnoteDefinition) => Event::Html(CowStr::from("</div></div>")),
        event => event,
    });
    // After the text's raw HTML became text: a settled reply's code block
    // sits in a box with its copy button.
    let events = events.flat_map(|event| match event {
        Event::Start(Tag::CodeBlock(kind)) if copy => vec![
            Event::Html(CowStr::from(CODE_OPEN)),
            Event::Start(Tag::CodeBlock(kind)),
        ],
        Event::End(TagEnd::CodeBlock) if copy => vec![
            Event::End(TagEnd::CodeBlock),
            Event::Html(CowStr::from(code_close())),
        ],
        event => vec![event],
    });
    pulldown_cmark::html::push_html(html, events);
}

/// A GFM alert's class suffix and title.
fn alert(kind: BlockQuoteKind) -> (&'static str, &'static str) {
    match kind {
        BlockQuoteKind::Note => ("note", "Note"),
        BlockQuoteKind::Tip => ("tip", "Tip"),
        BlockQuoteKind::Important => ("important", "Important"),
        BlockQuoteKind::Warning => ("warning", "Warning"),
        BlockQuoteKind::Caution => ("caution", "Caution"),
    }
}

/// The opening and closing tags of a link to `url`: an anchor that opens a
/// new tab without handing it this page, or a plain span for a URL the
/// page does not follow.
fn link_tags(url: &str, title: &str) -> (String, String) {
    if !safe_link(url) || url.is_empty() {
        return (
            "<span class=\"text-muted\">".to_owned(),
            "</span>".to_owned(),
        );
    }
    let title = if title.is_empty() {
        String::new()
    } else {
        format!(" title=\"{}\"", escape(title))
    };
    (
        format!(
            "<a href=\"{}\"{title} target=\"_blank\" rel=\"noopener noreferrer\" class=\"text-accent underline hover:text-fg\">",
            escape(url)
        ),
        "</a>".to_owned(),
    )
}

#[cfg(test)]
mod tests {
    use super::markdown_html;

    #[test]
    fn markdown_renders_its_structure() {
        let html = markdown_html("# Title\n\nSome **bold** and `code`.\n\n- one\n- two\n");
        assert!(html.contains("<h1>Title</h1>"), "{html}");
        assert!(html.contains("<strong>bold</strong>"), "{html}");
        assert!(html.contains("<code>code</code>"), "{html}");
        assert!(html.contains("<li>one</li>"), "{html}");
    }

    #[test]
    fn raw_html_is_shown_as_text() {
        let html =
            markdown_html("<script>alert(1)</script>\n\nInline <img src=x onerror=alert(1)> too.");
        assert!(!html.contains("<script>"), "{html}");
        assert!(!html.contains("<img"), "{html}");
        assert!(
            html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
            "{html}"
        );
        assert!(
            html.contains("&lt;img src=x onerror=alert(1)&gt;"),
            "{html}"
        );
    }

    #[test]
    fn links_are_neutralized_unless_safe_and_images_become_links() {
        let html =
            markdown_html("[ok](https://example.org/?a=1&b=\"2\") [bad](javascript:alert(1))");
        assert!(
            html.contains("href=\"https://example.org/?a=1&amp;b=&quot;2&quot;\""),
            "{html}"
        );
        assert!(html.contains("rel=\"noopener noreferrer\""), "{html}");
        assert!(!html.contains("javascript:"), "{html}");
        let html = markdown_html("![a cat](https://example.org/cat.png)");
        assert!(!html.contains("<img"), "{html}");
        assert!(html.contains(">a cat</a>"), "{html}");
    }

    #[test]
    fn math_carries_its_tex_escaped_for_the_typesetter() {
        let html = markdown_html("Inline \\(a<b\\) and $x$.\n\n$$\n\\frac{1}{2} & </span>\n$$\n");
        assert!(
            html.contains("<span class=\"math-inline\" data-math=\"inline\">a&lt;b</span>"),
            "{html}"
        );
        assert!(html.contains("data-math=\"inline\">x</span>"), "{html}");
        assert!(
            html.contains("data-math=\"display\">\\frac{1}{2} &amp; &lt;/span&gt;</span>"),
            "{html}"
        );
    }

    /// Bare URLs link like written links, through the same sanitizer.
    #[test]
    fn bare_urls_link_and_code_stays_text() {
        let html = markdown_html("Go to https://example.org/a. Not `https://code.example`.");
        assert!(html.contains("<a href=\"https://example.org/a\""), "{html}");
        assert!(html.contains("rel=\"noopener noreferrer\""), "{html}");
        assert!(!html.contains("href=\"https://code.example"), "{html}");
    }

    /// An alert keeps its kind; footnotes show their label where they are
    /// referenced and defined, whichever block each is in.
    #[test]
    fn alerts_and_footnotes_keep_what_they_say() {
        let html = markdown_html("> [!WARNING]\n> Careful.\n");
        assert!(html.contains("markdown-alert-warning"), "{html}");
        assert!(html.contains(">Warning</p>"), "{html}");
        assert!(html.contains("Careful."), "{html}");
        assert_eq!(html.matches("<blockquote").count(), 1, "{html}");
        assert_eq!(html.matches("</blockquote>").count(), 1, "{html}");

        let html = markdown_html("Claim.[^src]\n\nMore.\n\n[^src]: The source.\n");
        assert!(!html.contains("[^src]"), "{html}");
        assert_eq!(html.matches(">src</sup>").count(), 2, "{html}");
        assert!(html.contains("The source."), "{html}");
    }

    #[test]
    fn a_settled_reply_code_block_offers_a_copy_button_outside_its_code() {
        use cookie_agent_client_state::markdown::MarkdownDocument;
        let document = MarkdownDocument::new(
            "Run:\n\n```sh\nls -la\n```\n\n<button data-action=\"code-copy\">x</button>\n"
                .to_owned(),
        )
        .finished();
        let html = document
            .blocks()
            .map(|block| super::block_html(block, true).to_string())
            .collect::<String>();
        // One button, the page's: the text's own raw HTML stays text.
        assert_eq!(html.matches("<button").count(), 1, "{html}");
        let button = html.find("data-action=\"code-copy\"").expect("copy button");
        assert!(html.find("</pre>").expect("code") < button, "{html}");
        assert!(html.contains("&lt;button"), "{html}");
        // While text may still change it, a block offers none.
        let open = document
            .blocks()
            .map(|block| super::block_html(block, false).to_string())
            .collect::<String>();
        assert!(!open.contains("<button"), "{open}");
        assert!(
            open.contains("<pre><code class=\"language-sh\">ls -la\n</code></pre>"),
            "{open}"
        );
    }

    #[test]
    fn code_blocks_name_their_language_for_the_highlighter() {
        let html = markdown_html("```rust\nfn main() {}\n```\n");
        assert!(
            html.contains("<pre><code class=\"language-rust\">fn main() {}\n</code></pre>"),
            "{html}"
        );
    }
}
