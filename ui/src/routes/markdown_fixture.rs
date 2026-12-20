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

//! Test page for the Markdown component (CLOACINA-T-1532), built only with
//! the `e2e-fixtures` feature. It is the router fallback ([`Unmatched`]), so
//! the shipped route map stays as it is. `/e2e/markdown` shows a doc with markdown, raw
//! HTML and Mermaid blocks; `/e2e/markdown?doc=plain` shows a doc with no
//! Mermaid block. The page also loads the hyper theme, so the tests can set
//! all three themes.

use leptos::prelude::*;
use leptos_router::hooks::{use_location, use_query_map};

use crate::markdown::Markdown;
use crate::routes::stubs::NotFound;

const FULL: &str = r#"# Sample doc

Some **bold** text, a [link](https://example.com/docs) and a
[bad link](javascript:alert(1)).

- first item
- second item

| Step | Does |
|------|------|
| fetch | reads the input |
| store | writes the result |

```rust
fn main() { println!("hello"); }
```

<script>window.__rawHtmlRan = true;</script>

Inline <b>raw html</b> stays text.

```mermaid
flowchart LR
  fetch[Fetch] --> store[Store]
```

```mermaid
flowchart LR
  this is not -> valid ((
```

The end of the doc.
"#;

const PLAIN: &str = "# Plain doc\n\nNo diagrams here.\n";

/// The router fallback: the test page at `/e2e/markdown`, else Not found.
#[component]
pub fn Unmatched() -> impl IntoView {
    if use_location().pathname.get_untracked() == "/e2e/markdown" {
        view! { <MarkdownFixture /> }.into_any()
    } else {
        view! { <NotFound /> }.into_any()
    }
}

#[component]
fn MarkdownFixture() -> impl IntoView {
    let query = use_query_map();
    let source = Signal::derive(move || {
        match query.with(|q| q.get("doc")).as_deref() {
            Some("plain") => PLAIN,
            _ => FULL,
        }
        .to_string()
    });
    view! {
        <style>{aurora_leptos::HYPER_CSS}</style>
        <main>
            <Markdown source=source />
        </main>
    }
}
