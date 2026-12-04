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

//! Prints the provider manifest (`provider.json`) to stdout — the packaging
//! step (`cloacinactl constructor package --native`) runs this to materialize
//! the manifest the macro cannot write itself.

fn main() {
    let manifest = cloacina_provider_iceberg::__provider_manifest();
    println!(
        "{}",
        serde_json::to_string_pretty(&manifest).expect("serialize provider manifest")
    );
}
