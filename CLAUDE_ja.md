# CLAUDE_ja.md

`CLAUDE.md` の日本語版（人間の読者向け）。編集時は両方を同期させること。

## プロジェクト

**Rust + Slint** 製のネイティブタスク管理アプリ（単一プロセス、WebView なし、IPC なし）。
`varubogu/flequit`（SvelteKit + Tauri）からの移植版。
対象: デスクトップ、次に Android / iOS、加えて Web（UI のみ。ブラウザ内には保存しない）。

## ルール

- 無関係なコードをユーザーの確認なしに変更しない。

## アーキテクチャ不変条件

`./scripts/check-crate-deps.sh` で検証されるもの:

- クレート依存方向:
  `flequit-types → flequit-model → flequit-query → flequit-repository → flequit-core →
  flequit-infrastructure-* → flequit-infrastructure → flequit-ui → flequit-app`
  （`flequit-platform` は `flequit-types` のみ、ブラウザの入口 `flequit-web` は
  `flequit-ui`・`flequit-infrastructure-web`・`flequit-model`・`flequit-platform` のみに依存）
- `flequit-sync`（アプリと同期サーバの共通部分）は `flequit-infrastructure-automerge` の上、
  `flequit-server` と `flequit-infrastructure-remote` は `flequit-sync` の上に置く。どれも UI・core・アプリ用の保存に依存せず、
  アプリは `flequit-server` に依存しない。
- `flequit-query`（検索・繰り返し・予定表。アプリと同期サーバの共通部分）は純粋な計算だけ。Slint・Tokio・データベースを使わない。
- `flequit-web-api`（ブラウザと同期サーバの間の型）は `flequit-model` だけに依存する。
- `flequit-infrastructure-web`（ブラウザの保存。メモリと同期サーバへの要求）は `flequit-core` と `flequit-web-api` の上に置く。
  データベース・Automerge・ほかの `flequit-infrastructure*` を使わない。core・UI・アプリはこれに依存しない。
- `flequit-ui`・`flequit-core`・`flequit-repository` はブラウザ向けにも組み立てる。データベース・`flequit-infrastructure*`・
  Tokio のランタイムとタイマーを使わない（`flequit_platform::runtime` を使う。`tokio::sync` はよい）。
- `#[cfg(target_os / target_arch)]` は **`flequit-platform` の内部にのみ** 書く。
  プラットフォーム別エントリポイントは代わりに Cargo feature で切り替える。

自動検証されないもの:

- `crates/` の下のフォルダは、誰が使うかを表す: `shared`（アプリと同期サーバ）、`client`（アプリとブラウザ）、
  `infrastructure`（その保存と通信）、`server`、`testing`。
- `.slint` は業務ロジックを持たず、ドメイン型を扱わない。
- `flequit-core` の facade を呼ぶのは ViewModel のみ。UI から repository を呼ばない。
- UI とコアは OS API を直接呼ばない。`flequit-platform` を経由する。
- UI スレッドをブロックしない。バックグラウンドからの UI 更新は `upgrade_in_event_loop()` 経由のみ。
- レスポンシブ分岐は **ウィンドウ幅** で行う。ターゲット OS で分岐しない。

## 参照先

- 残作業・確定済みの設計判断: `plans/plan.md`
- 設計 / ルール / 要件 / コマンド: `docs/ja/develop/`（正本）
- `.codex/skills/` は生成物。`.claude/skills/` を編集し、`./scripts/sync-agent-skills.sh` を実行する。
