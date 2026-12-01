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

fn main() {
    // CLOACINA-T-1230: with the `python` feature the binary links libpython,
    // so it needs the rpath to it. A build without the feature links no
    // Python and gets no rpath.
    if std::env::var_os("CARGO_FEATURE_PYTHON").is_some() {
        cloacina_build::configure();
    }
}
