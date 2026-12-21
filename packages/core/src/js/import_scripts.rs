// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The literal URLs a classic worker script passes to `importScripts`, found with Wind's parser
//! so the engine can fetch them before V8 runs the script.

pub(crate) use crate::js::wind_import_scripts::import_scripts_literals;
