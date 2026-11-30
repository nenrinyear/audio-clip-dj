# Audio Clip DJ

macOSとWindows向けのBGM・効果音の本番用ポン出しアプリです（Rust + Tauri 2）。再生・混合・全停止の最終判断はRust側が持ちます。

設計の詳細は [SPEC.md](SPEC.md)（仕様案）、開発上の指針は [AGENTS.md](AGENTS.md) にあります。

## 主な機能

- **プロジェクト**：公演ごとにフォルダで保存（`project.json` と `assets/`）。音源はプロジェクト内へコピーされ、全体を読み取れるか検査されます。編集は自動保存され、保存中に強制終了しても最後に保存が完了した状態へ戻ります。
- **パッド**：1ページ4列×4行の16個。名前・種別（BGM/効果音）・色・キー・再生開始・終了位置・音量を持ち、BGMはループとフェード、効果音は再生中にもう一度押したときの動作を設定できます。キー割当はプロジェクト全体で一意です。
- **操作状態**：準備 → リハーサル → 本番 → 全停止後 → 出力異常。本番開始時は会場出力・全パッドの準備・キー割当を検査し、問題があればページ名・パッド名と理由を表示します。
- **再生**：効果音の重ね再生、BGMのクロスフェード切替（既定500 ms）、再生中のBGMの位置維持、BGMフェードアウト停止、`Esc` での即時全停止（確認ダイアログなし）。
- **会場出力**：設定した機器・端子に固定します。既定デバイスの変更・USB切断・排他取得失敗でも別の機器へ自動切替しません。機器が切れたら全停止し、再接続・出力テスト・操作者の再開を経て復帰します。
- **試聴（モニター）出力**：会場と重ならない端子で独立した音量を持ち、音源を開始位置から試聴できます。試聴の機器が切れても会場出力は継続します。本番・リハーサル中は Shift+パッド（または Shift+キー）で特定のキューを試聴出力へ送れます（試聴の分離）。
- **音量**：パッド → BGM/効果音グループ → マスター → ピークリミッター（左右に同じ減衰を適用）→ 会場出力の順に適用します。試聴は独立した音量を持ちます。
- **サンプルレート**：機器の推奨値を初期値とし、実際に適用したサンプルレートを再生開始後に表示します。

## 出力方式の対応状況

| OS | 方式 | 状態 |
| --- | --- | --- |
| Windows | WASAPI 共有 | 対応 |
| Windows | ASIO | 対応（SDK 必須、下記参照） |
| Windows | WASAPI 排他 | 会場出力で選択可能（実機未検証） |
| macOS | Core Audio | 対応 |

## 受け入れ基準と実機検証

SPEC の「初版の受け入れ基準」（発音遅延、連打と全停止、誤出力、試聴の分離、連続運転、持ち運び、異常復帰）は、機器・ドライバーに依存するため**実機での検証が必要です**。本リポジトリのコードはそれらの検証を完了していません。実機で確認が必要な項目と、確認済みの構成を記録してください。

macOS で BlackHole 2ch を使用できる場合は、次のコマンドで、先読み BGM のループと効果音の重ね再生を2時間実行できます。短い動作確認には環境変数 `AUDIO_CLIP_DJ_SOAK_SECONDS` で秒数を指定できます。

```sh
caffeinate -i cargo test --manifest-path src-tauri/Cargo.toml --lib core_audio_streamed_bgm_with_repeated_effects -- --ignored
```

この試験で確認するのは仮想出力の再生状態とエラーです。物理機器での合否判定には、使用した OS・出力方式・機器・ドライバー・チャンネル・サンプルレート・バッファを記録し、物理出力の録音とプロセスのメモリ推移を残してください。Windows の WASAPI 共有・排他と ASIO、macOS の Core Audio の各構成で、SPEC の受け入れ基準を個別に確認します。

## 既知の制限・設計判断

- **長尺BGMのメモリ**：会場BGMは冒頭の最大1秒をメモリに保持し、続きは最大3秒分を別スレッドで先読みします。効果音は全体をデコードして保持します。準備時にプロジェクト全体のバッファ予算（256 MiB）を超える素材を通知します。
- **バッファサイズ**：機器の推奨値を使用します。会場出力では直近の音声コールバックで受け取ったフレーム数を表示します。機器内部のバッファ容量や総遅延とは異なります。
- **WASAPI 排他**：固定の機器を選び、出力 1–2 にステレオ16-bit PCMを送ります。機器の既定サンプルレートで排他取得できない場合はエラーを表示します。
- 自動保存はデバウンス（約600 ms）で行われます。

## 開発

Node.js、Rust、Tauri 2の各OS向け依存関係を用意し、`pnpm install` の後に `pnpm tauri dev` で起動します。`pnpm build` と `cargo test --manifest-path src-tauri/Cargo.toml --lib` でビルドとテストを実行します。リリースビルド（インストーラ等のバンドル）は `pnpm tauri build` で生成されます（`src-tauri/target/release/bundle/`）。

Windowsでは標準ビルドにASIOを含めます。CPALのASIOビルドにはLLVM/ClangとSteinberg ASIO SDKが必要です。SDKの配置、`CPAL_ASIO_DIR`、`LIBCLANG_PATH` の設定については [CPALのASIOビルド手順](https://github.com/RustAudio/cpal#compiling-for-asio) を参照してください。ASIO対応ドライバーは利用するPCに別途必要です。SDKを含む配布物を作る前に、適用するSDKのライセンスと配布条件を確認してください。ASIOを省いた開発ビルドは `pnpm tauri dev -- -- --no-default-features` で起動できます（テストも同様に `cargo test --manifest-path src-tauri/Cargo.toml --no-default-features --lib`）。

## GitHub Releases への公開

`src-tauri/tauri.conf.json` の `version` と一致する `vMAJOR.MINOR.PATCH` タグを、公開したいコミットに付けて GitHub に push します。例えばバージョン `0.1.0` の場合は次のとおりです。

```sh
git tag -s v0.1.0 -m "Release v0.1.0"
git push origin v0.1.0
```

GitHub Actions は macOS のユニバーサル DMG（Apple Silicon・Intel）と Windows x64 の NSIS インストーラー（`-setup.exe`）を作成します。両方のビルドが成功すると、タグに対応する GitHub Release に公開します。Windows の配布版は WASAPI 構成で、ASIO を使う場合は上記の開発手順でビルドしてください。macOS はアドホック署名でビルドします。macOS の公証、Windows のコード署名、自動更新用の署名とメタデータは別途設定が必要です。

## ライセンス

本ソフトウェアは [MIT ライセンス](LICENSE) の下で提供されています。

