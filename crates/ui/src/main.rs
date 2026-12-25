#[cfg(target_arch = "wasm32")]
fn main() {
    seal_rust_ui::mount();
}

#[cfg(not(target_arch = "wasm32"))]
fn main() {
    eprintln!("Toribakoの画面はwasm専用です。crates/uiで `trunk serve` を実行してください。");
}
