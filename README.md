# Audio Clip DJ

macOSとWindows向けのBGM・効果音再生アプリです。現在は開発中であり、本番用の受け入れ試験を完了していません。

## 開発

Node.js、Rust、Tauri 2の各OS向け依存関係を用意し、`npm install` の後に `npm run tauri dev` で起動します。`npm run build` と `cargo test --manifest-path src-tauri/Cargo.toml --lib` でビルドとテストを実行します。

Windowsでは標準ビルドにASIOを含めます。CPALのASIOビルドにはLLVM/ClangとSteinberg ASIO SDKが必要です。SDKの配置、`CPAL_ASIO_DIR`、`LIBCLANG_PATH` の設定については [CPALのASIOビルド手順](https://github.com/RustAudio/cpal#compiling-for-asio) を参照してください。ASIO対応ドライバーは利用するPCに別途必要です。SDKを含む配布物を作る前に、適用するSDKのライセンスと配布条件を確認してください。ASIOを省いた開発ビルドは `npm run tauri dev -- -- --no-default-features` で起動できます。

WindowsのWASAPI共有とASIO、macOSのCore Audioを出力先として列挙します。WASAPI排他モードは開発中です。機器・チャンネル構成や切断時の動作は実機での検証が必要です。
