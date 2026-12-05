# SoundCloud Plus 0.2
Rust + egui 製の軽量SoundCloudクライアント(非公式・ブラウザエンジンなし・広告なし)

## 機能
- 検索(曲/ユーザー/プレイリスト)、SoundCloud URL貼り付けで曲・プレイリスト・ユーザーを開く
- トレンド(ジャンル別 トップ/ニュー&ホット)、関連曲、アーティストページ
- ローカルのライク / プレイリスト / 履歴 / キュー(次に再生・追加・削除)
- シャッフル、リピート(なし/全曲/1曲)、再生速度、スリープタイマー
- 波形シークバー、コメント表示(時刻クリックでシーク)
- ダウンロード(Music/SoundCloud Plus)、リンクコピー、ブラウザで開く
- ビジュアライザー3種、背景(画像/GIF/WebP, cover表示, 暗さ調整)、常に手前
- OSメディアキー+再生コントロール(Windows SMTC / macOS / Linux MPRIS)
- 設定・ライブラリの自動保存
- 任意でOAuthトークンを設定するとライク同期・フィード・マイライクが使えます

## ビルド
    cargo run --release
Linux: libgtk-3-dev libasound2-dev libdbus-1-dev libxkbcommon-dev が必要
