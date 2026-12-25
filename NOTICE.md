# 謝辞とライセンス表示

Toribako（とりばこ）は GPL-3.0-only で配布します（[LICENSE](LICENSE)）。

## 参考にしたプロジェクト

- **Seal**（JunkFood02/Seal）— 機能と画面構成の参考。Toribakoは
  Sealの名前・コード・文面・画像・ロゴ・配色を複製していません。
  Sealは GPL-3.0 で公開されています。
  https://github.com/JunkFood02/Seal

## 同梱・利用するソフトウェア

Android版には次のソフトウェアを同梱します。各ライセンスの条件に従います。

- **youtubedl-android**（GPL-3.0）— Androidでyt-dlp・FFmpeg・aria2cを
  実行するためのライブラリ。
  https://github.com/JunkFood02/youtubedl-android
- **yt-dlp**（Unlicense。一部ISC/MITのコードを含む）— 動画情報の取得と
  ダウンロード。https://github.com/yt-dlp/yt-dlp
- **FFmpeg**（LGPL-2.1以降。構成によりGPL）— 映像と音声の結合・変換。
  https://ffmpeg.org/
- **aria2**（GPL-2.0系）— 外部ダウンローダーとして選んだ場合のみ使用。
  https://aria2.github.io/
- **Python**（PSF License）— yt-dlpの実行環境。
  https://www.python.org/
- **QuickJS**（MIT）— yt-dlpのJavaScriptチャレンジ解決。
  https://bellard.org/quickjs/

## ライブラリ

Rustクレート（Tauri、Leptos、serde、ureq、rustls等）は crates.io 公式配布を
版固定で利用しています。各クレートのライセンスは `Cargo.lock` と
各クレートの配布物に記載されています。主なものは MIT / Apache-2.0 です。
yt-dlp更新の署名検証には純RustのOpenPGP実装 `pgp`（rPGP、MIT OR
Apache-2.0）を使います。

## アイコン

アプリのアイコンは生成画像を元に作りました。公開前に必要なら
ベクター化や描き直しを行います。
