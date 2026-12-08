/*
 *  Copyright 2025-2026 Colliery Software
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

//! CLOACINA-T-0553 / COLLIERY-I-0101: the timezone-aware cron expression evaluator now lives
//! in `cloacina-workflow`. Packaged cdylibs depend on `cloacina-workflow` but
//! not on `cloacina`, so the code that the `#[trigger(cron = "...")]` macro
//! emits can use it there. This module re-exports it for engine code.

pub use cloacina_workflow::cron_evaluator::{CronError, CronEvaluator};
