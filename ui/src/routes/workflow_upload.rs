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

//! Workflow package upload (T-0657 / UC-3), parity port of
//! `WorkflowUpload.tsx`: pick a `.cloacina` file → upload (multipart over the
//! wasm client) → result, behind the write gate. Busy state rather than a
//! byte-progress bar, same as the React SPA.
//!
//! A signed package has the signature of its author in the archive
//! (CLOACINA-T-1780), so the form takes one file. The UI does not sign: the
//! private key stays on the publisher's machine.

use aurora_leptos::components::{Alert, Button, PageHeader};
use aurora_leptos::tokens::token;
use cloacina_client::ClientError;
use leptos::prelude::*;
use wasm_bindgen::JsCast;

use crate::auth::{client_for, use_auth};

async fn file_bytes(file: &web_sys::File) -> Result<Vec<u8>, String> {
    let buf = wasm_bindgen_futures::JsFuture::from(file.array_buffer())
        .await
        .map_err(|_| "could not read the selected file".to_string())?;
    Ok(js_sys::Uint8Array::new(&buf).to_vec())
}

/// The codes of a refused package (the upload route in
/// `crates/cloacina-server/src/routes/workflows.rs`) that the title of the
/// alert shows. The text of the server says what to do.
const REFUSALS: [&str; 6] = [
    "signature_required",
    "malformed_signature",
    "untrusted_signer",
    "signer_revoked",
    "version_not_semver",
    "version_from_old_release",
];

/// What the form shows for a failed upload: a title (the code, when the server
/// refused the package) and the text.
fn upload_error(e: &ClientError) -> (Option<&'static str>, String) {
    let code = e
        .code()
        .and_then(|code| REFUSALS.into_iter().find(|c| *c == code));
    match e {
        // The server's own words, without the client's "authentication:"
        // prefix: a 403 here is the signature check, not the key.
        ClientError::Auth(m) | ClientError::InvalidRequest(m) if code.is_some() => {
            (code, m.to_string())
        }
        _ => (code, e.to_string()),
    }
}

#[component]
pub fn WorkflowUpload() -> impl IntoView {
    let auth = use_auth();
    let file = RwSignal::new(Option::<web_sys::File>::None);
    let uploading = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let error_code = RwSignal::new(Option::<&'static str>::None);
    let uploaded = RwSignal::new(Option::<String>::None); // package name for the View link
    let input_ref = NodeRef::<leptos::html::Input>::new();

    let clear_result = move || {
        error.set(String::new());
        error_code.set(None);
        uploaded.set(None);
    };

    let on_pick = move |_| {
        if let Some(input) = input_ref.get_untracked() {
            let el: &web_sys::HtmlInputElement = &input;
            file.set(el.files().and_then(|l| l.get(0)));
            clear_result();
        }
    };

    let do_upload = move || {
        let Some(f) = file.get_untracked() else {
            return;
        };
        let Some(conn) = auth.connection() else {
            return;
        };
        uploading.set(true);
        clear_result();
        leptos::task::spawn_local(async move {
            let result = async {
                let bytes = file_bytes(&f).await.map_err(|e| (None, e))?;
                let client = client_for(&conn).map_err(|e| (None, e))?;
                client
                    .upload_workflow(bytes, None)
                    .await
                    .map_err(|e| upload_error(&e))
            }
            .await;
            uploading.set(false);
            match result {
                Ok(res) => uploaded.set(Some(res.package_id)),
                Err((code, text)) => {
                    error_code.set(code);
                    error.set(text);
                }
            }
        });
    };

    view! {
        <div class="app-page app-narrow-sm">
            <PageHeader
                title="Upload workflow"
                sub="Register a compiled .cloacina package for this tenant."
                back_href="/workflows"
                back_label="Workflows"
            />

            <Show
                when=move || auth.can_write()
                fallback=|| view! {
                    <Alert title="Write access required" color=token::GOLD>
                        "You need write access to upload packages."
                    </Alert>
                }
            >
                <div class="app-panel app-col app-col--loose">
                    // The native picker is hidden; the drop zone opens it.
                    <input
                        node_ref=input_ref
                        type="file"
                        accept=".cloacina"
                        class="cl-sr-only"
                        tabindex="-1"
                        aria-hidden="true"
                        on:change=on_pick
                    />
                    <button
                        type="button"
                        class="app-dropzone"
                        on:click=move |_| {
                            if let Some(input) = input_ref.get_untracked() {
                                input.unchecked_ref::<web_sys::HtmlElement>().click();
                            }
                        }
                    >
                        <span class="app-text app-fg2 app-block">
                            {move || if file.get().is_some() { "Selected file" } else { "Choose a .cloacina package" }}
                        </span>
                        <span class="app-dropzone__file" class:app-dropzone__file--set=move || file.get().is_some()>
                            {move || file.get().map(|f| f.name()).unwrap_or_else(|| "click to browse".into())}
                        </span>
                    </button>

                    <Button
                        loading=uploading
                        loading_label="Uploading…"
                        disabled=Signal::derive(move || file.get().is_none())
                        on_click=Callback::new(move |_| do_upload())
                    >
                        "↑ Upload"
                    </Button>

                    <Show when=move || !error.get().is_empty()>
                        <Alert
                            // Built each time the alert shows: an upload
                            // clears the error before it starts.
                            title=error_code
                                .get_untracked()
                                .map(|c| format!("Upload refused: {c}"))
                                .unwrap_or_else(|| "Upload failed".to_string())
                            color=token::BAD
                        >
                            {move || error.get()}
                        </Alert>
                    </Show>

                    <Show when=move || uploaded.get().is_some()>
                        <Alert title="Uploaded" color=token::OK>
                            "Package registered. "
                            <a
                                class="app-link"
                                href=move || format!(
                                    "/workflows/{}",
                                    urlencoding::encode(&uploaded.get().unwrap_or_default())
                                )
                            >
                                "View"
                            </a>
                        </Alert>
                    </Show>
                </div>
            </Show>
        </div>
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    /// Each refusal as the client gives it: the status, and the message of the
    /// server with what to do.
    #[test]
    fn each_refused_package_shows_the_code_and_the_words_of_the_server() {
        for (status, code) in [
            (403, "signature_required"),
            (400, "malformed_signature"),
            (403, "untrusted_signer"),
            (403, "signer_revoked"),
            (400, "version_not_semver"),
            (400, "version_from_old_release"),
        ] {
            let text = "Sign the package with a different trusted key.";
            let body = serde_json::json!({"code": code, "error": text});
            let shown = upload_error(&ClientError::from_status(status, body));
            assert_eq!(shown, (Some(code), text.to_string()));
        }
    }

    #[test]
    fn other_failures_are_shown_as_they_are() {
        let err = ClientError::from_status(
            400,
            serde_json::json!({"code": "invalid_request", "error": "no 'file' field in multipart request"}),
        );
        assert_eq!(upload_error(&err), (None, err.to_string()));
        let err = ClientError::from_status(
            403,
            serde_json::json!({"code": "forbidden", "error": "write role required"}),
        );
        assert_eq!(upload_error(&err).0, None);
    }
}
