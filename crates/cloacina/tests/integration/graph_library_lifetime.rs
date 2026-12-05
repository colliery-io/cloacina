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

//! CLOACINA-T-1226: an unloaded graph keeps its library open.
//!
//! Closing a cdylib corrupts the `inventory` list that fidius builds (see
//! `PackageLoader`), so the host never closes a package library. These tests
//! load the `reactor-subscriber-rust` graph, fire it, drop it as an unload
//! does, check that its library is still mapped, then load and fire it again.

use std::collections::BTreeSet;

use cloacina::computation_graph::packaging_bridge::build_declaration_from_ffi;
use cloacina::computation_graph::{GraphResult, InputCache, SourceName};

/// The temp file name `LoadedGraphPlugin` writes each graph library to.
const GRAPH_IMAGE_MARK: &str = "graph_plugin.";

fn fixture_dylib(name: &str) -> Option<Vec<u8>> {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set");
    let root = std::path::PathBuf::from(&manifest_dir)
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let ext = if cfg!(target_os = "macos") {
        "dylib"
    } else {
        "so"
    };
    let lib = format!("lib{}.{}", name.replace('-', "_"), ext);
    ["debug", "release"].iter().find_map(|profile| {
        let path = root
            .join(format!("examples/fixtures/{}", name))
            .join("target")
            .join(profile)
            .join(&lib);
        std::fs::read(path).ok()
    })
}

/// The names of the images of this process that are graph libraries.
#[cfg(target_os = "macos")]
#[allow(deprecated)] // libc points to the mach2 crate; these two calls are enough here.
fn graph_images() -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    // SAFETY: dyld's image list is read with its own functions; a name is a
    // C string owned by dyld.
    unsafe {
        for i in 0..libc::_dyld_image_count() {
            let ptr = libc::_dyld_get_image_name(i);
            if ptr.is_null() {
                continue;
            }
            let name = std::ffi::CStr::from_ptr(ptr).to_string_lossy().into_owned();
            if name.contains(GRAPH_IMAGE_MARK) {
                names.insert(name);
            }
        }
    }
    names
}

#[cfg(target_os = "linux")]
fn graph_images() -> BTreeSet<String> {
    unsafe extern "C" fn each(
        info: *mut libc::dl_phdr_info,
        _size: libc::size_t,
        data: *mut libc::c_void,
    ) -> libc::c_int {
        // SAFETY: `data` is the set passed below; `dlpi_name` is a C string
        // owned by the loader, or null.
        unsafe {
            let names = &mut *(data as *mut BTreeSet<String>);
            let ptr = (*info).dlpi_name;
            if !ptr.is_null() {
                let name = std::ffi::CStr::from_ptr(ptr).to_string_lossy().into_owned();
                if name.contains(GRAPH_IMAGE_MARK) {
                    names.insert(name);
                }
            }
        }
        0
    }
    let mut names = BTreeSet::new();
    // SAFETY: the callback only writes to `names`, which outlives the call.
    unsafe {
        libc::dl_iterate_phdr(
            Some(each),
            &mut names as *mut BTreeSet<String> as *mut libc::c_void,
        );
    }
    names
}

fn input_cache() -> InputCache {
    let mut cache = InputCache::new();
    for (source, value) in [("alpha", 1.5), ("beta", 2.0)] {
        let event = serde_json::to_vec(&serde_json::json!({ "value": value })).unwrap();
        cache.update(SourceName::new(source), bincode::serialize(&event).unwrap());
    }
    cache
}

/// The firing ran in the library and completed. The fixture's terminal
/// output is a typed struct, so the library sends no JSON copy of it.
fn assert_fired(result: GraphResult) {
    assert!(
        matches!(result, GraphResult::Completed { .. }),
        "graph firing did not complete: {:?}",
        result
    );
}

#[tokio::test]
async fn unloaded_graph_keeps_its_library_open() {
    let Some(bytes) = fixture_dylib("reactor-subscriber-rust") else {
        eprintln!("Skipping: reactor-subscriber-rust not built");
        return;
    };
    let before = graph_images();

    let meta = {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("describe.lib");
        std::fs::write(&path, &bytes).unwrap();
        let loaded = fidius_host::loader::load_library(&path).expect("load fixture");
        let plugin = loaded.plugins.into_iter().next().expect("one plugin");
        let handle = fidius_host::PluginHandle::from_loaded(plugin);
        let meta: cloacina_workflow_plugin::GraphPackageMetadata = handle
            .call_method(cloacina_workflow_plugin::METHOD_GET_GRAPH_METADATA, &())
            .expect("get_graph_metadata");
        // Never close a package library (see `PackageLoader`).
        std::mem::forget(handle);
        meta
    };

    // Load and fire.
    let declaration = build_declaration_from_ffi(&meta, bytes.clone()).expect("a declaration");
    assert_fired((declaration.reactor.graph_fn)(input_cache()).await);
    let opened: BTreeSet<String> = graph_images().difference(&before).cloned().collect();
    assert!(
        !opened.is_empty(),
        "the graph library should be in the image list after the load"
    );

    // Unload: the scheduler drops the declaration, and with it the graph
    // function that holds the library.
    drop(declaration);
    let after_unload = graph_images();
    let closed: Vec<&String> = opened.difference(&after_unload).collect();
    assert!(
        closed.is_empty(),
        "an unloaded graph must keep its library open; closed: {:?}",
        closed
    );

    // Load again and fire.
    let declaration = build_declaration_from_ffi(&meta, bytes).expect("a declaration");
    assert_fired((declaration.reactor.graph_fn)(input_cache()).await);
}
