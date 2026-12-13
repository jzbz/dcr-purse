// Copyright (c) 2026 The dcr-purse developers
// Use of this source code is governed by an ISC license that can be found in
// the LICENSE file.

//! Re-exports the shared cancellation context from [`purse_ctx`] (ADR-0008).

pub use purse_ctx::{AfterFuncStop, CANCELED, Cancel, Ctx};
