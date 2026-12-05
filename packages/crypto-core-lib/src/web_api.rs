//! The browser API of the sync engine, exported from the second WASM module
//! (`kamori_engine`) that the web app runs in a dedicated Worker.

use wasm_bindgen::prelude::*;

/// The version of the core that this engine module was built from.
#[wasm_bindgen]
pub fn engine_version() -> String {
    env!("CARGO_PKG_VERSION").to_owned()
}
