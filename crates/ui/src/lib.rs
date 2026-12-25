//! Toribako（とりばこ）のLeptos画面。
//!
//! Tauriアプリ内では実エンジン（Tauriコマンド経由のyt-dlp実行）とつながり、
//! ブラウザ単体（trunk serve）ではモック表示になる。
//! 状態の型は `seal-rust-core` のものをできるだけ使う。

#[cfg(target_arch = "wasm32")]
mod app;
#[cfg(target_arch = "wasm32")]
mod tauri;

#[cfg(target_arch = "wasm32")]
pub use app::mount;

/// ホスト向けビルド用の空実装。画面はwasm32でのみ動く。
#[cfg(not(target_arch = "wasm32"))]
pub fn mount() {}
