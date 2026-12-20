/*
 *  Copyright 2026 Colliery Software
 *
 *  Licensed under the Apache License, Version 2.0 (the "License");
 *  you may not use this file except in compliance with the License.
 *  You may obtain a copy of the License at
 *
 *      http://www.apache.org/licenses/LICENSE-2.0
 *
 *  Unless required by applicable law or agreed to in writing, software
 *  distributed under the License is distributed on an "AS IS" BASIS,
 *  WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 *  See the License for the specific language governing permissions and
 *  limitations under the License.
 */

//! Package docs as markdown, with Mermaid diagrams (CLOACINA-T-1532).
//!
//! [`to_html`] turns markdown into HTML with `pulldown-cmark`. Raw HTML in the
//! source is shown as text. A link or image whose URL has a scheme other than
//! `http`, `https` or `mailto` keeps its text and loses the URL. A code block
//! of language `mermaid` becomes a `.app-mermaid` block that holds its source.
//!
//! [`Markdown`] shows that HTML. When it has `.app-mermaid` blocks, it calls
//! `markdown.js`, which loads the Mermaid bundled with the UI (`index.html`
//! copies it to `dist/`) and draws each block in strict security mode, in the
//! colours of the active theme. A doc with no Mermaid block loads no Mermaid.

use leptos::prelude::*;
use pulldown_cmark::{CodeBlockKind, CowStr, Event, Options, Parser, Tag, TagEnd, html};
use wasm_bindgen::prelude::wasm_bindgen;

#[wasm_bindgen(module = "/src/markdown.js")]
extern "C" {
    /// Draws each `.app-mermaid` block under `container`.
    #[wasm_bindgen(js_name = renderDiagrams)]
    fn render_diagrams(container: &web_sys::Element);
}

/// A doc converted to HTML.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rendered {
    /// Safe HTML: no markup from the source, no script URLs.
    pub html: String,
    /// The number of `mermaid` code blocks.
    pub diagrams: usize,
}

/// Markdown → HTML. See the module doc for what is kept and what is not.
pub fn to_html(source: &str) -> Rendered {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut events = Vec::new();
    let mut diagrams = 0;
    let mut in_mermaid = false;
    let mut dropped_link = false;
    for event in Parser::new_ext(source, options) {
        match event {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(ref lang)))
                if lang.split_whitespace().next() == Some("mermaid") =>
            {
                in_mermaid = true;
                diagrams += 1;
                events.push(Event::Html(CowStr::Borrowed(
                    r#"<div class="app-mermaid" data-state="pending"><pre class="app-mermaid__source"><code>"#,
                )));
            }
            Event::End(TagEnd::CodeBlock) if in_mermaid => {
                in_mermaid = false;
                events.push(Event::Html(CowStr::Borrowed("</code></pre></div>\n")));
            }
            // Raw HTML from the source: shown as text, never as markup.
            Event::Html(text) | Event::InlineHtml(text) => events.push(Event::Text(text)),
            Event::Start(Tag::HtmlBlock) => events.push(Event::Start(Tag::Paragraph)),
            Event::End(TagEnd::HtmlBlock) => events.push(Event::End(TagEnd::Paragraph)),
            Event::Start(Tag::Link { ref dest_url, .. } | Tag::Image { ref dest_url, .. })
                if !safe_url(dest_url) =>
            {
                dropped_link = true;
            }
            Event::End(TagEnd::Link | TagEnd::Image) if dropped_link => dropped_link = false,
            other => events.push(other),
        }
    }
    let mut out = String::with_capacity(source.len() * 3 / 2);
    html::push_html(&mut out, events.into_iter());
    Rendered {
        html: out,
        diagrams,
    }
}

/// True for a relative URL or one with the scheme `http`, `https` or
/// `mailto`. Anything else (`javascript:`, `data:`, `vbscript:`, ...) is not
/// kept.
fn safe_url(url: &str) -> bool {
    match url.find([':', '/', '?', '#']) {
        Some(i) if url.as_bytes()[i] == b':' => {
            let scheme = url[..i].to_ascii_lowercase();
            matches!(scheme.as_str(), "http" | "https" | "mailto")
        }
        _ => true,
    }
}

/// Renders a markdown doc, with Mermaid diagrams. `source` may be a plain
/// `String` or a signal.
#[component]
pub fn Markdown(#[prop(into)] source: Signal<String>) -> impl IntoView {
    let container = NodeRef::<leptos::html::Div>::new();
    let rendered = Memo::new(move |_| to_html(&source.get()));
    Effect::new(move |_| {
        let diagrams = rendered.with(|r| r.diagrams);
        if diagrams > 0
            && let Some(el) = container.get()
        {
            render_diagrams(&el);
        }
    });
    view! { <div class="app-markdown" node_ref=container inner_html=move || rendered.with(|r| r.html.clone())></div> }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn html(source: &str) -> String {
        to_html(source).html
    }

    #[test]
    fn renders_headings_lists_tables_links_and_code() {
        let out = html(
            "# Title\n\n- one\n- two\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n\
             [docs](https://example.com/x)\n\n```rust\nlet x = 1 < 2;\n```\n",
        );
        assert!(out.contains("<h1>Title</h1>"), "{out}");
        assert!(out.contains("<li>one</li>"), "{out}");
        assert!(
            out.contains("<table>") && out.contains("<td>2</td>"),
            "{out}"
        );
        assert!(
            out.contains(r#"<a href="https://example.com/x">docs</a>"#),
            "{out}"
        );
        assert!(
            out.contains(r#"<pre><code class="language-rust">let x = 1 &lt; 2;"#),
            "{out}"
        );
    }

    #[test]
    fn raw_html_shows_as_text() {
        let out =
            html("<script>alert(1)</script>\n\nSome <b>bold</b> and <img src=x onerror=y>.\n");
        assert!(!out.contains("<script"), "{out}");
        assert!(!out.contains("<b>"), "{out}");
        assert!(!out.contains("<img"), "{out}");
        assert!(
            out.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
            "{out}"
        );
        assert!(out.contains("&lt;b&gt;bold&lt;/b&gt;"), "{out}");
    }

    #[test]
    fn script_urls_lose_the_link_and_keep_the_text() {
        let out = html(
            "[a](javascript:alert(1)) [b](JavaScript:x) [c](data:text/html,x) ![d](vbscript:x)\n",
        );
        assert!(!out.contains("href"), "{out}");
        assert!(!out.contains("<img"), "{out}");
        assert!(!out.to_ascii_lowercase().contains("script:"), "{out}");
        for text in ["a", "b", "c", "d"] {
            assert!(out.contains(text), "{out}");
        }
    }

    #[test]
    fn relative_and_mail_links_are_kept() {
        let out =
            html("[a](/workflows/x) [b](#part) [c](mailto:team@example.com) [d](page?q=a:b)\n");
        assert_eq!(out.matches("<a href=").count(), 4, "{out}");
    }

    #[test]
    fn mermaid_blocks_become_diagram_blocks_with_their_source() {
        let r = to_html("Intro\n\n```mermaid\nflowchart LR\n  A --> B\n```\n\nAfter\n");
        assert_eq!(r.diagrams, 1);
        assert!(
            r.html.contains(
                "<div class=\"app-mermaid\" data-state=\"pending\"><pre class=\"app-mermaid__source\">\
                 <code>flowchart LR\n  A --&gt; B\n</code></pre></div>"
            ),
            "{}",
            r.html
        );
        assert!(r.html.contains("<p>After</p>"), "{}", r.html);
        assert!(!r.html.contains("language-mermaid"), "{}", r.html);
    }

    #[test]
    fn mermaid_source_is_escaped() {
        let r = to_html("```mermaid\nflowchart LR\n  A[\"<img src=x onerror=y>\"] --> B\n```\n");
        assert!(!r.html.contains("<img"), "{}", r.html);
        assert!(r.html.contains("&lt;img src=x onerror=y&gt;"), "{}", r.html);
    }

    #[test]
    fn a_doc_with_no_mermaid_block_counts_none() {
        assert_eq!(to_html("```rust\nfn main() {}\n```\n").diagrams, 0);
        assert_eq!(to_html("    indented code\n").diagrams, 0);
        assert_eq!(to_html("").diagrams, 0);
    }

    #[test]
    fn the_mermaid_bundle_path_matches_index_html() {
        const INDEX_HTML: &str = include_str!("../index.html");
        const GLUE: &str = include_str!("markdown.js");
        let dir = INDEX_HTML
            .split("href=\"vendor/")
            .nth(1)
            .and_then(|s| s.split('"').next())
            .expect("index.html copies vendor/mermaid-<version>");
        assert!(dir.starts_with("mermaid-"), "{dir}");
        assert!(
            GLUE.contains(&format!("\"/{dir}/mermaid.esm.min.mjs\"")),
            "markdown.js must load /{dir}/mermaid.esm.min.mjs"
        );
        let vendored = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("vendor")
            .join(dir);
        assert!(vendored.join("mermaid.esm.min.mjs").is_file());
        assert!(vendored.join("LICENSE").is_file());
    }
}
