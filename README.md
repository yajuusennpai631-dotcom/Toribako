# Toribako（とりばこ）

JunkFood02/Seal v1.13.1を参考に、Rustで作り直す実験プロジェクト。
表示名はToribako（とりばこ）。同名・商標・ストア等の確認は
公開前に必要で、まだ行っていない。
Sealの名前は使わない。内部コードネームは `seal-rust` のままである。

リポジトリ: https://github.com/yajuusennpai631-dotcom/Toribako
アプリの自動更新は、このリポジトリのGitHub Releasesを見ます。

ライセンスはGPL-3.0-only（[LICENSE](LICENSE)）。
謝辞と同梱ソフトウェアのライセンス表示は [NOTICE.md](NOTICE.md) にあります。

## 方針

- アプリのロジックとUIをRustにする（Tauri 2 + Leptos）
- yt-dlp自体は当面、外部エンジンとして使う
- AndroidとPCの両方を狙う（Android版はarm64-v8a向けAPKまで到達、実機確認が残る）
- 直接リンク向けに、Toribako専用の高速ダウンロードエンジン
  「すずめ便（Suzumebin）」を育てる。名前の由来は、アイコンの雀が
  再生マークを運ぶイメージ。開発者とClaudeの試作rdlを土台にした
- ライセンスはGPL-3.0-only

## 現在の状態

- `crates/core`: URL検証、安全固定引数（`--ignore-config` 等）を含む
  yt-dlp引数生成、進捗解析（aria2cの進捗行も含む）、状態遷移
- `crates/core`: 動画情報モデル、履歴（JSON Lines、秘密情報は保存しない）、
  設定（JSON、壊れたら既定値へ戻る）、ダウンロードキュー
- `crates/core`（`direct-download` 機能）: すずめ便の直接取得エンジン。
  Range対応時の複数接続分割取得、Range非対応時の単一取得、
  セグメントごとのリトライ、失敗時の再開、キャンセルと一時停止、
  速度制限、SHA-256確認、HTML内のメディアURL探索
- `crates/engine`: yt-dlpの起動、進捗イベント、キュー実行、
  キャンセル（プロセスグループごと停止）、履歴記録、設定読み書き。
  すずめ便の配線（直接リンク・ページ候補・形式の直接URL取得、
  一時停止・再開、扱えない形式の標準経路フォールバック通知）と
  アプリ更新（GitHub Releases確認・APK取得・インストール画面）もここ
- `crates/app`: Tauri 2のアプリ本体。表示名Toribako、
  identifierは暫定の `dev.toribako.provisional`。
  アイコンは選定した雀と漆のお椀の案（生成画像。Androidの
  ランチャーアイコンとadaptive icon、Tauri側アイコンへ反映済み。
  公開前に必要ならベクター化や描き直しが残る）
- `crates/ui`: Leptosの画面（ホーム、ダウンロード、履歴、設定）。
  Tauri内では実エンジンとつながり、ブラウザ単体ではモック表示になる
- `crates/cli`: 情報表示、複数URLのキュー実行、履歴、設定、
  すずめ便の `direct` コマンド

デスクトップではyt-dlp（とFFmpeg）がPATHに入っている必要がある。
配布用パッケージと正式な署名はまだない。

### Android版（2026-12-25）

- TauriのAndroidプロジェクト（`crates/app/gen/android`）を生成し、
  youtubedl-android 0.18.1（library / ffmpeg / aria2c、GPL-3.0）を
  Gradle依存として同梱した。対象はarm64-v8aのみ、minSdk 24、
  compileSdk / targetSdk 36
- 同梱物の版はAARの中身で確認した。yt-dlp 2025.11.12、
  Python 3.12、QuickJS 2025-04-26。FFmpegはlibavcodec 61系
  （FFmpeg 7.1系）、aria2cの正確な版は未確認
- Rust側の実行部分だけをAndroid用に差し替え、Kotlinグルー
  （`ToribakoEngine.kt`）へJNIで委ねる。引数生成・進捗解析・
  キュー・履歴・設定はPC版と同じRustコードで、安全固定引数
  （`--ignore-config`、`--no-plugin-dirs`、`--no-remote-components`）も
  そのまま渡す。シェルは経由しない
- 保存はアプリ専用フォルダへ書いてから、完了後にMediaStoreで
  Downloads/Toribakoへ公開する。共有メニューからのURL受け取り、
  ダウンロード中のフォアグラウンドサービスと通知（キャンセル付き）も入れた
- 試せるAPKは `android/toribako-0.1.10-arm64.apk`（約65MB）。
  リリースビルドをデバッグ用鍵で署名した試作で、正式な配布署名ではない。
  スマホへ送って開き、「不明なアプリのインストール」を許可して入れる。
  0.1.0を入れた端末では署名鍵が違うため、一度アンインストールしてから入れる。
  0.1.1以降は同じ鍵なので上書き更新できる。
  初回起動時はエンジンの展開に時間がかかることがある
- 0.1.0は実機で起動直後に停止を繰り返した。R8の難読化でJNIから
  名前で呼ぶメソッド名が消えていたのが最優先候補で、keepルールを追加した。
  0.1.1は起動したがエンジン初期化でExceptionInInitializerErrorになった。
  YoutubeDLの静的初期化が使うJackson/commonsも難読化で壊れていた疑いが強く、
  Sealに合わせて難読化自体を切り（-dontobfuscate）、関係範囲をkeepした。
  初期化はApplication起動直後から裏で行い、失敗時は段階と根本原因を画面に出す。
  起動に失敗した場合は理由を画面に出し、記録を
  `Android/data/dev.toribako.provisional/files/toribako-crash.log` へ残す
- 貼り付けボタンはAndroidのClipboardManagerで読む橋渡しを追加した
  （WebViewのクリップボード読み取りは権限で止まるため）。
  貼り付け・共有テキストからはURL部分だけを取り出す。
  起動中に共有されたURLは、画面へ戻ったときに取り直す
- 0.1.3で、ランチャーアイコンを選定画像（雀と漆のお椀）へ差し替えた
  （それまではAndroid側だけ初期状態のアイコンのままだった）。
  プレイリストの情報取得は一覧だけ軽く取る形にし、待ちと再試行を絞り、
  タイムアウト既定を120秒へ上げた。Androidの情報JSONは行の切り捨てを
  通さず全体で受け取る。プレイリストで選んだ項目は項目ごとに
  ダウンロードし、履歴とDownloads公開も項目・ファイル単位になる。
  情報取得のキャンセルはエンジン側まで届く。
  設定画面にアプリ版とyt-dlp版を表示する
- 同梱native libraryのELFアラインメントは、実ファイルの `.so` が
  すべて16KB（0x4000）であることを確認した。`.zip.so` はzipペイロードで
  ELFではないため対象外。圧縮同梱＋インストール時展開
  （`useLegacyPackaging = true`）を使っている
- 0.1.7で、プレイリストのダウンロードが「待機中」のまま進まない
  問題への対策を入れた。開始直後の進捗イベントを捨てず、ジョブ
  ごとの行で全体サマリー・実行中・曲ごとの状態を見せる。
  抽出中の作業内容と経過も表示し、停滞が続く場合は注意パネルを
  出す。ダウンロードの待ちには上限を付け（接続のタイムアウトと
  リトライ上限、進みがない場合の既定180秒）、同時実行数を
  設定で1〜4に変更できるようにした。投稿者はartist・creator等の
  別名も取り込み、取れない項目は「不明」と出さず省略する。
  実機で15件プレイリストが最後まで進むかの確認は残る
- 0.1.8で、設定保存時に種類の表記が画面とRust側で食い違い
  保存できない問題を直した。古い大文字表記の設定も読み込める。更新APKの完了処理が
  Androidでハードリンク権限エラーになる問題も直し、rename・
  コピーへ切り替える形にした。更新画面のSHA-256表示は短くした
- 0.1.9で、プレイリストの停滞を直した。プレイリスト項目では
  ページ探索を飛ばして情報取得へ直行し、探索自体にも全体期限25秒と
  キャンセル確認付き分割読み取りを入れた。候補の大きさ確認は並行化した。
  探索・情報取得・標準への切り替え・ダウンロード開始で段階イベントを送り、
  5秒ハートビートで作業内容・経過・段階期限を画面へ出す。接続数は
  ダウンロード開始まで出さない。抽出段階は無出力60秒で止め、失敗した曲は
  理由を残して次へ進む。一時停止はすずめ便で実際にダウンロードしている
  間だけ許可する。シートには一覧件数と選択件数を出し、重複曲へ印を付け、
  再取得時はmedia_idで選択を保持する。開始処理には再入ガードを入れた。
  同時実行は、抽出とダウンロードの完全分離・次の曲の抽出先行は見送り、
  既定を1から2へ上げて待機理由を表示する形にした（旧設定で1だった場合も
  一度だけ2へ移行する）
- 0.1.10で、自動更新のインストール画面が保存場所の設定で開けない問題を直した。
- 0.1.9で、yt-dlpの検証付き更新を設定画面へ入れた。youtubedl-androidの
  検証なし更新は使わず、公式GitHub Releases（安定版は `yt-dlp/yt-dlp`、
  夜間版は `yt-dlp/yt-dlp-nightly-builds`）からだけ取得する。
  `SHA2-256SUMS` のOpenPGP署名をアプリ固定の公式公開鍵
  （指紋 `AC0CBBE6848D6A873464AF4E57CF65933B5A7581`）で検証し、
  SUMSのハッシュ、GitHub APIの資産digest、実ファイルSHA-256の
  三者一致を確認してから入れ替える。署名検証は純Rustの `pgp` クレート
  （rPGP）で、実リリースのSUMS＋署名フィクスチャと、1バイト改ざんで
  失敗するテストを通している。入れ替え先は
  `noBackupFilesDir/youtubedl-android/yt-dlp/yt-dlp` で、同じフォルダ内で
  renameし、現行を `yt-dlp.prev` へ1世代保持する。入れ替え後に
  `--version` で動作確認し、失敗時は前の版へ戻す。版記録はprefsと
  `toribako-ytdlp.json` の二重で、起動時に実ファイルの `version.py` と
  照合し、同梱版が新しければ入れ替える。初回でも同梱版2025.11.12を
  表示する。チャンネルは安定版既定で夜間版も選べ、ダウングレードはしない。
  「前の版に戻す」「同梱版に戻す」も用意した。自動確認は12時間間隔で
  知らせるだけで、自動インストールはしない。実行中・待機中ダウンロードが
  ある間は更新ボタンを無効化する
- エミュレータや実機での動作確認はまだできていない。初期化、情報取得、
  ダウンロード、キャンセル、Downloads公開、共有、通知は実機確認が残る
- 正式な署名鍵、他ABIは残件
- アプリ更新のため `REQUEST_INSTALL_PACKAGES` 権限を宣言している。
  GitHub Releasesから取得したAPKのインストール画面を開くためで、
  実際にインストールするかはAndroidの画面で利用者が決める。
  許可が無い場合は設定画面へ案内する。署名が今のアプリと違うAPKは
  インストールできない（その旨を画面メッセージでも知らせる）

### ダウンローダーの選択（標準 / aria2c / すずめ便）

設定で標準 / aria2c / すずめ便を選べる（設定JSONでは
`downloader: "standard" | "aria2c" | "suzumebin"`）。既定は標準。
aria2cが見つからないときは案内を出し、勝手に導入しない。
接続数は同時ダウンロード数との掛け算で合計16接続までに調整される
（相手サーバーへ過剰な接続を張らないための上限）。

すずめ便を選ぶと、直接メディアリンク（mp4/webm/m4v/mp3/m4a等）は
yt-dlpを介さず直接取得し、ページURLはHTML内のメディア候補を探す
（候補1件ならそのまま、複数なら候補IDで選ぶ。候補URLは画面・履歴・
設定・状態ファイルへ残さず、エンジンのメモリ上だけに置く）。
yt-dlpで取得した動画でも、選択形式が単一ファイルの直接URLで
取得できる場合はすずめ便で取得する。HLS/DASH、映像・音声分離で
結合が必要、字幕・サムネイル・メタデータ埋め込み要求時など
扱えない場合は、失敗させず標準の方法へ戻し、その旨を画面へ知らせる。
進捗・速度・残り時間・接続数、一時停止・再開・キャンセルに対応する。

埋め込みの方針: すずめ便では字幕・サムネイル・メタデータの
埋め込みを行わない。直接リンク・ページ候補・yt-dlp形式の
どの経路でも、埋め込み要求があれば黙って無視せず、通知して
標準の方法へ戻す（候補経路では解決済みの候補URLを標準の方法で
取得する）。そのため `embed_metadata` の既定はfalseで、
旧設定（version 2以下）でtrueだった場合は一度だけfalseへ移行する。
理由は、既定trueだとすずめ便を選んでも常に標準へ戻ってしまい、
機能が実質使えなかったため。埋め込みが欲しい場合は設定で
有効化でき、その場合は標準の方法で埋め込まれる。
取得後にFFmpegでメタデータだけ埋め込む案は、Android側に
FFmpegを直接呼ぶ橋渡しが無く実機確認もできないため採らなかった。

HLS/DASHのフラグメント並列取得と接続数の自動調整は入れていない。
理由は、マニフェスト解析・フラグメント結合・復号まわりを誤ると
壊れたファイルを「成功」として残す危険があり、標準経路（yt-dlp）が
既に正しく扱えるため。接続数は設定値と合計上限で十分に制御できる。

### アプリの自動更新

起動時にGitHub Releases
（https://github.com/yajuusennpai631-dotcom/Toribako/releases）の
最新版を確認し、今より新しければ画面へ知らせる。確認は前回から
12時間空け、失敗時は静かに無視する。設定
（`update_check_enabled`、既定true）で自動確認を切れる。
更新時はAPKをアプリ専用フォルダへダウンロードし、大きさと
リリース資産のdigest（SHA-256）があればそれを確認してから、
Androidのインストール画面を開く。取得先はGitHub公式ドメイン
だけに限定し、リダイレクト先もhttpsのみ・許可ドメインのみ・
ポート指定なし・認証情報なしを厳格に確認する。資産URLは
対象リポジトリ（yajuusennpai631-dotcom/Toribako）の
`/releases/download/` 配下か、GitHub公式配信ドメインだけを
受け付ける。arm64向けAPKが無いリリースでは別ABIを選ばず、
更新できない旨を知らせる。プレリリース表記（`-beta`等）は
同じ数値の正式版より新しく扱わない。更新APKは取得前に
大きさ上限（512MiB）を確認する。個人情報や端末情報は送らない。
APKの自動ビルドとリリース作成のワークフロー案は
`.github/workflows/android-release.yml` にある。署名鍵は
リポジトリへ入れずGitHub Secrets前提で、鍵が無い場合は
ビルド確認だけ行いリリースは作らない。その場合の未署名
artifactはビルド確認用であり、配布・自動更新には使わない
（名前にもunsignedと付く）。ワークフローのRustは
`rust-toolchain.toml`（版・ターゲット込み）から入れ、
ActionsはコミットSHAで固定し、書き込み権限は
リリース作成ジョブだけに絞っている。
ビルドに必要なバイナリ（アイコンPNGとgradle-wrapper.jar）は、
初回アップロード経路がテキストしか運べなかったため
`assets/build-binaries.json` にbase64で置いてある。クローン後に
`python3 scripts/restore-build-binaries.py` で復元する（CIでも
ビルド前に自動で復元する）。署名鍵は含まれていない。
ui-screenshotsとicon-conceptsの画像は同じ理由で未収録で、
後から通常のgit pushで追加する。

### すずめ便の安全確認と再開

- http/httpsのみ。URL内の認証情報は受け付けない
- プライベート・ループバック・リンクローカル等の接続先は既定で拒否する
  （リダイレクト先も同じ確認を通す。`--allow-private` はローカル確認用）
- 保存先は指定フォルダの中に閉じ、既存ファイルは上書きしない。
  `.part`・状態ファイル・その一時ファイル・保存先が
  シンボリックリンクの場合は、リンクを辿らず開始を拒否する
  （保存先フォルダの外へ書かないため）
- 1ファイルの大きさ上限（既定16GiB、設定 `max_download_bytes` /
  CLIの `settings set max-download-gib` で変更可）を超える
  全体サイズが分かった時点で、確保や書き込みの前に失敗する。
  大きさが事前に分からない単一取得でも、上限を超えたら止める
- ダウンロード中は `<名前>.part` へ書き、完了後に本来の名前へ変える。
  再開用の `<名前>.part.json` には署名付きURLや認証情報を平文で残さず、
  接続先の指紋、サイズ、セグメントの完了状況、ETag等だけを残す。
  失敗時は両方残して再開でき、キャンセル時は両方消える

依存クレートはcrates.io公式配布を版固定で使っている。
serde 1.0.230 / serde_json 1.0.157 / libc 0.2.192 /
wasm-bindgen 0.2.130 / js-sys 0.3.107 / wasm-bindgen-futures 0.4.80 /
ureq 2.12.1 / url 2.5.9 / sha2 0.11.3（いずれもMIT OR Apache-2.0）、
leptos 0.8.23 / serde-wasm-bindgen 0.6.5（MIT）、
tauri 2.13.1 / tauri-build 2.8.1（Apache-2.0 OR MIT）、
jni 0.21.1 / ndk-context 0.1.1（MIT OR Apache-2.0、Androidのみ）。
画面のビルドにはtrunk 0.22.3（MIT/Apache-2.0）を使う。
ureq・url・sha2はcoreの `direct-download` 機能を有効にしたときだけ入り、
wasm画面へは漏れない。署名検証用の `pgp` 0.21.1（MIT OR Apache-2.0、
作者dignifiedquire、リポジトリrpgp/rpgp）もcoreの `ytdlp-signature`
機能を有効にしたときだけ入り、wasm画面へは漏れない。

## 試し方

Rust、yt-dlp、FFmpegが必要。TauriアプリにはOSごとのシステム依存
（Linuxではlibwebkit2gtk-4.1-dev等）も要る。

アプリ（開発時。画面はtrunk serve、アプリ本体はcargoで起動する）:

```sh
cd crates/ui && trunk serve   # 別ターミナルで
cargo run -p seal-rust-app
```

配布用ビルドでは `crates/ui/dist` を埋め込む形になる
（`trunk build --release` の後にアプリをビルドする）。

CLI:

```sh
cargo test --workspace
cargo run -p seal-rust-cli -- info "https://example.com/watch?v=..."
cargo run -p seal-rust-cli -- download "https://example.com/watch?v=..." --max-height 720
cargo run -p seal-rust-cli -- download "https://example.com/watch?v=..." --downloader aria2c --aria2c-connections 8
cargo run -p seal-rust-cli -- download "https://example.com/movie.mp4" --downloader suzumebin
cargo run -p seal-rust-cli -- direct "https://example.com/movie.mp4" --connections 8
cargo run -p seal-rust-cli -- direct "https://example.com/watch-page" --speed-limit-kib 1024
cargo run -p seal-rust-cli -- history
cargo run -p seal-rust-cli -- settings
cargo run -p seal-rust-cli -- settings set downloader aria2c
cargo run -p seal-rust-cli -- settings set direct-connections 8
cargo run -p seal-rust-cli -- settings set downloader suzumebin
cargo run -p seal-rust-cli -- settings set update-check true
```

`direct` はページURLならHTML内のメディアURLを探し、候補が複数なら
署名らしい部分を伏せて一覧を出す。ダウンロードしてよい動画や
音声だけに使うこと。

画面だけをブラウザで見る場合（モック表示になる）:

```sh
cd crates/ui
trunk serve
```

スクリーンショットは `ui-screenshots/` にある
（スマホ幅390pxとPC幅1280pxの全画面、横はみ出しと
コンソールエラーなしを確認済み。Tauri実機画面も含む）。
