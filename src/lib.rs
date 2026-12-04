pub mod stats;
pub mod task;
pub mod time;
pub mod utils;
#[cfg(all(
    target_feature = "atomics",
    target_feature = "bulk-memory",
    target_feature = "mutable-globals"
))]
mod worker;

#[cfg(not(target_arch = "wasm32"))]
compile_error!("This crate can only be compiled for wasm32-unknown-unknown target");

#[cfg(test)]
mod tests {
    use wasm_bindgen::JsCast as _;
    use wasm_bindgen_test::*;

    wasm_bindgen_test_configure!(run_in_browser);

    /// Whether `condition` holds within a second, checked again after each
    /// millisecond.
    #[cfg(all(
        target_feature = "atomics",
        target_feature = "bulk-memory",
        target_feature = "mutable-globals"
    ))]
    pub(crate) async fn holds_within_a_second(condition: impl Fn() -> bool) -> bool {
        let start = js_sys::Date::now();
        while !condition() {
            if js_sys::Date::now() - start > 1000.0 {
                return false;
            }
            crate::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        true
    }

    /// The API is for Rust only: the module exports none of its functions or
    /// types to JavaScript.
    #[wasm_bindgen_test]
    fn test_exports_no_javascript_api() {
        let module = wasm_bindgen::module().unchecked_into::<js_sys::WebAssembly::Module>();
        let exported: Vec<String> = js_sys::WebAssembly::Module::exports(&module)
            .iter()
            .filter_map(|export| {
                js_sys::Reflect::get(&export, &"name".into())
                    .ok()?
                    .as_string()
            })
            .filter(|name| {
                let name = name.to_lowercase();
                ["spawn", "sleep", "joinhandle"]
                    .iter()
                    .any(|api| name.starts_with(api))
            })
            .collect();
        assert!(exported.is_empty(), "exported to JavaScript: {exported:?}");
    }
}
