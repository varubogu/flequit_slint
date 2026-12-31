# Automerge 同期キュー設計書

書き込みを SQLite だけで確定させ、Automerge への反映はキューを介してバックグラウンドで行う仕組み。
Automerge の保存を待たずに操作を終えることで、UI の応答を速くする。

> 実装の正本は `crates/infrastructure/flequit-infrastructure/src/automerge_sync/` と
> `crates/infrastructure/flequit-infrastructure-sqlite/src/infrastructure/automerge_sync_queue.rs`。
> 本書は方針・状態遷移・運用ルールのみを述べる。
> テーブル定義は [`entity/automerge-sync-queue.md`](./entity/automerge-sync-queue.md)。

## 1. 背景

以前は統合リポジトリ（`flequit-infrastructure/src/unified/`）が書き込みのたびに
SQLite と Automerge の両方へ順に書き込み、両方が終わってから応答していた。
削除は SQLite のトランザクションの中で Automerge を更新し、失敗したら Automerge を
スナップショットから戻していた。

Automerge への書き込みはプロジェクト単位のドキュメント全体を読み、書き換えて保存するため遅かった
（その後、集合を Map にして差分だけを書く形に改めた。[`automerge-structure.md`](./automerge-structure.md)）。
読み取りは SQLite だけで完結しているので、Automerge が書き込みの応答時間に入っている必要はない。

## 2. 全体の流れ

```text
統合リポジトリ（書き込み）
  BEGIN
    1. キューへ INSERT（Automerge へ反映する変更。最初の文）
    2. SQLite 本体の CRUD（*_with_txn）
  COMMIT ── 失敗したら ROLLBACK（キューの行も消える）
    │ 通知
    ▼
ワーカー（バックグラウンド）
    3. キューを id 順に読み、Automerge へ適用
    4. 適用に成功したら processed に更新
    5. processed になって 30 日経った行を削除
```

- **原子性**: エンティティの変更とキューの行は同じトランザクションで確定する。
  SQLite に残った変更は必ずキューにもあり、ロールバックした変更はどちらにも残らない
- **応答**: 呼び出し側（Facade → ViewModel）はコミットの時点で戻る。Automerge の保存を待たない
- **読み取り**: 画面の読み取りはこれまでどおり SQLite だけで行う。Automerge の遅れは見えない

## 3. キューの状態

| 状態 | 意味 | 次の状態 |
| --- | --- | --- |
| `pending` | Automerge へ未反映。失敗後の再試行待ちも含む | `processed` / `failed` |
| `processed` | Automerge への適用が成功した | 30 日後に削除 |
| `failed` | 反映を諦めた。調査用に残し、自動では削除しない | `pending`（再投入）/ `processed`（保存済みの内容で直した） |

失敗した `pending` の行には `attempts`（試行回数）、`last_error`、`next_attempt_at`（次に試す時刻）が入る。

## 4. 変更の表現

1 行が Automerge への 1 回の操作に対応する。`payload` は `AutomergeChange` の JSON。
各種類は、キュー導入前に統合リポジトリが Automerge リポジトリへ直接行っていた呼び出しと 1 対 1 に対応する。

| 対象 | 操作 |
| --- | --- |
| アカウント・ユーザー・プロジェクト | 保存 / 削除 |
| タスクリスト・タスク（サブタスクを含む）・タグ・繰り返しルール | 保存 / 削除 |
| タスクのタグ、担当者、繰り返し（関連） | 追加 / 解除 / 親の関連をすべて解除 / タグを指す関連をすべて解除 |
| タグブックマーク | 作成 / 更新 / 削除 |
| ゴミ箱（論理削除） | プロジェクト・タスクリスト・タスク・タグの削除と復元 |

- **反映先ドキュメント**（`document_key`）: `project:{project_id}`、`account`、`user` のいずれか。
  タグブックマークはユーザードキュメントに入るので `user`
- **互換性**: アプリの更新をまたいでキューに行が残ることがある。形式を変えるときは古い行を読めるようにする
  （フィールドの追加は既定値付き、それ以外は新しい種類を足す）
- **旧サブタスクの行**: サブタスクがタスクに統合される前の種類（`sub_task` / `sub_task_tag` /
  `sub_task_assignment` / `sub_task_recurrence`）は新しく作らないが、読み取りのために残す。
  ドキュメントの旧集合をタスクへ移した後に、親を持つタスクの保存・削除、タスクのタグ・担当者の操作として当てる。
  `sub_task_recurrence` は何もしない（[`automerge-structure.md`](./automerge-structure.md) の「以前のサブタスクの集合」）
- **論理削除**: タスクの論理削除は配下のタスクも同じ時刻で削除済みにし、復元は同じ時刻に削除された配下を戻す

## 5. ワーカー

### 起動と停止

- `flequit-app` が起動時に開始する。最初に `failed` の行があればログに出し（[§6](#6-反映を諦めた変更の確認と再投入)）、
  前回の残りを反映し、処理済みの古い行を掃除する
- コミットのたびに通知を受けて起きる。通知が無くても 60 秒ごとにキューを見る
- **バックグラウンドへ移るとき**（モバイルの `LifecycleEvent::Suspend`）は、その場でキューを反映する。
  OS はこの通知をメインスレッドで送り、すぐ戻ることを求めるため最大 2 秒で待つのをやめる。
  待つ間はプロセスが止められないので、この間に反映を済ませる。残りは再開後か次回起動時に反映される
- アプリ終了時は、残りの行を最大 3 秒まで反映してから止まる。
  間に合わなかった行は SQLite に残り、次回起動時に反映される
- ワーカーが止まったら **Automerge-Repo を止める**（`RepoHandle::stop`）。Automerge-Repo は
  止まるときに変更のあるドキュメントをファイルへ保存し終えてから戻るので、直前に反映した変更もファイルに残る。
  保存は最大 2 秒まで待つ。ワーカーが時間内に止まらなかった場合は止めない
  （実行中の適用が停止後の Automerge-Repo へ書き込むと panic するため）

### 適用の順序

- 行は id 順（キューに入った順）に 1 件ずつ適用する
- 同じドキュメントの行は必ずこの順を守る。先行する行が再試行待ちの間、
  同じドキュメントの後続の行は追い越さない
- 別のドキュメントの行は止めずに進める

### 失敗と再試行

| 失敗の種類 | 扱い |
| --- | --- |
| 一時的なエラー（I/O、Automerge の読み書きなど） | `pending` のまま、1, 2, 4, … 秒（上限 5 分）の間隔で再試行する |
| 10 回失敗した | `failed` にする |
| 入力が原因で再試行しても直らないエラー（`payload` を読めない、未対応の操作、検証エラー、変換エラー） | すぐに `failed` にする |

`failed` にした行は同じドキュメントの後続を止めない。後続が同じエンティティの保存なら
（保存はそのエンティティを新しい内容に合わせる）、その時点で Automerge は SQLite に追いつく。
追いつかなかった分は、次の同期の初めか設定画面から直す（[保存済みの内容で直す](#保存済みの内容で直す)）。

### 冪等性

ワーカーは各行を **少なくとも 1 回** 適用する（適用後、`processed` へ更新する前に終了すると、
次回もう一度適用する）。そのため適用は冪等にする。

- 保存はエンティティを新しい内容に合わせる（変わったフィールドだけを書く。
  [`automerge-structure.md`](./automerge-structure.md#書き込みは差分だけ)）
- 削除・関連の解除は「すでに無い」を成功として扱う
- 復元は「すでに削除済みでない」を成功として扱う

### 掃除

`processed` になって 30 日（`processed_at` 基準）経った行を削除する。
起動時と、その後 24 時間ごとに行う。`pending` と `failed` は消さない。

ただし **ドキュメントごとに最も新しい `processed` の行は残す**。`failed` の行を戻してよいか
（同じドキュメントの後の行が反映済みでないか）の判断に使うため（[§6](#6-反映を諦めた変更の確認と再投入)）。
残るのはドキュメントあたり 1 行だけなので、テーブルは増え続けない。

## 6. 反映を諦めた変更の確認と再投入

`failed` の行は自動では消えず、再試行もしない。調べて戻す手段を用意する。

- **ログ**: ワーカーの起動時に `failed` の件数と、古い順に最大 20 行（id・種類・反映先・試行回数・
  登録日時・最後のエラー）を警告として出す
- **設定画面の「データ同期」**: 件数と `failed` の一覧を表示し、行ごとまたはまとめて再投入するか、
  保存済みの内容で直せる
  （[`page/settings/settings.md`](../ui/page/settings/settings.md)）。
  UI からは `SyncDiagnosticsPort`（`flequit-core`）と `sync_diagnostics_facades` を通して呼ぶ

### 再投入の規則

再投入は `failed` の行を `pending` に戻し、`attempts` を 0 に、`next_attempt_at` を空にする
（`last_error` は調査のため残す）。行の id は変えないので、同じドキュメントのまだ反映していない後続より先に適用される。

**同じドキュメントで後の行がすでに `processed` なら戻さない**。保存は「エンティティを行の内容に合わせる」
操作なので、古い行を後から当てると Automerge を新しい内容から古い内容へ巻き戻してしまう。
戻せなかった行は `failed` のまま残し、結果として件数を返す（画面に表示する）。

| 結果 | 意味 |
| --- | --- |
| 再投入した | `pending` に戻した。ワーカーを起こしてすぐ反映させる |
| 新しい変更が反映済み | 同じドキュメントの後の行が `processed`。戻すと巻き戻すため戻さない |
| 対象外 | 行が無いか、すでに `failed` ではない |

判定と更新は 1 つの `UPDATE ... WHERE NOT EXISTS (...)` で行う。判定の後にワーカーが後の行を
反映しても、順序が崩れた状態で戻すことはない。判定には後の `processed` の行が要るため、
掃除はドキュメントごとに最も新しい `processed` の行を残す（[§5 掃除](#掃除)）。

### 保存済みの内容で直す

再投入できない行は、行の変更を当てる代わりに、反映先のドキュメントを SQLite の今の内容に合わせて直す
（`repair_failed_sync_changes`）。再投入できる行や、`payload` を読めない行も同じ方法で直る。

- **ドキュメントは作り直さない**。作り直すと履歴と署名が切れ、ほかの端末と同期できなくなる。
  SQLite と違うところだけを 1 つの変更として書き、ふだんの反映と同じく署名する
- **違うところが無ければ何も書かない**。書いた人と時刻だけの違いも書かない
  （ほかの人の記録を自分の名前で書き直さないため）
- SQLite に無いものは、ゴミ箱と同じく `deleted` にする。消したタスクやタグへの関連、消したリストに残るタスク、
  どこからも指されない繰り返しルールは、戻すときのためにそのまま残す
- メンバーや署名の起点など、SQLite に置いていないものには触れない。所有者でない人は、プロジェクトの削除と
  所有者の変更を書かない（書いても、ほかの端末が受け取らない）
- 変更を書いたことにする②は、諦めた変更を書いた②。分からなければ、この端末の既定の②
- 直したら、読む前までにあった `failed` の行を `processed` にする（`last_error` は残す）。
  再試行待ちの行がある、読んでいる間に書き込みが続いた、などで直せなければ `failed` のまま残す
- `account` は端末に閉じていて署名しないので、アカウントの保存と削除をそのまま当てる

**ほかの端末の変更を取り込んで、まだ SQLite を作り直していないとき**は、Automerge の今の内容と比べない。
取り込んだ変更が SQLite に無いので、取り消してしまう。取り込む前の時点（作り直しの印に控えてある。
[`folder-sync.md`](./folder-sync.md)）と比べ、そこから枝分かれした変更として書く。両方の変更が残る。

直すのは次の 2 つのとき。

- 設定画面の「保存済みの内容で直す」を押したとき。直した数と直せなかった数（どちらもドキュメントの数）を表示する
- 同期フォルダ・同期サーバとの同期の初め。`failed` を残したままほかの端末の変更を取り込み、SQLite を作り直すと、
  届いていない変更が手元からも消えるため

## 7. トランザクションとロック

- **キューの INSERT をトランザクションの最初の文にする**。SQLite は読み取りから書き込みへ
  切り替わるときに別の接続が書き込み中だと、待たずに `SQLITE_BUSY` を返すことがある。
  最初に書き込めば書き込みロックの取得をビジータイムアウト内で待つ形になり、
  ワーカーの状態更新と重なっても失敗しない
- ワーカーの SQLite 更新（`processed` への更新など）は 1 文ずつ自動コミットで行い、ロックを短く保つ
- `*_with_txn` の中で「同じトランザクションで作った行」を読む必要がある場合は、プールの別接続ではなく
  渡されたトランザクションで読む（例: タスク保存時のタグ存在確認。プロジェクトの復元でタグとタスクを
  1 トランザクションで戻すため）

## 8. Automerge を読む処理（読み取りバリア）

Automerge にしか無いデータを読む処理は、キューが未反映だと古い内容を読んでしまう。
現状これに当たるのは **ゴミ箱からの復元** だけ（削除済みのデータは SQLite から消えている）。

1. 対象プロジェクトのドキュメントの未反映の行を、その場で反映する（`flush_document`）。
   再試行待ちで残った場合はエラーにする
2. Automerge から削除済みのデータを読む
3. 「SQLite への再作成 + 復元のキュー登録」を 1 トランザクションで確定する

復元は Facade から `TransactionalRestorePort`（`flequit-core`）を通して呼ぶ。
削除の `TransactionalDeletionPort` と同じく、トランザクションとキューは `flequit-infrastructure` に閉じる。

## 9. ストレージ設定ごとの動作

| SQLite | Automerge | 書き込み | ワーカー |
| --- | --- | --- | --- |
| ○ | ○ | SQLite + キュー（本書の方式）。アプリはこの構成 | 起動する |
| ○ | × | SQLite だけ。キューには入れない | 起動しない |
| × | ○ | Automerge へ直接書き込む（キューを置く場所が無いため） | 起動しない |

## 10. 制約と既知の制限

- **Automerge のファイル書き込みの完了は確認できない**。Automerge-Repo（0.3）はドキュメントの変更を
  バックグラウンドのスレッドで保存し、完了を通知しない（失敗もログに出すだけ）。
  そのため `processed` は「Automerge ドキュメントへの適用が成功した」ことを表す。
  適用直後の数ミリ秒の間にプロセスが落ちると、その変更はファイルに残らず再送もされない。
  キュー導入前も同じ条件だった。通常の終了では Automerge-Repo を止めて保存を待つので（[§5](#起動と停止)）、
  この問題が残るのは強制終了とクラッシュだけ
- **Automerge は SQLite より遅れる**。ワーカーが追いつくまで Automerge は古い。
  端末間の同期は、送る前に未反映の行を反映する（[`folder-sync.md`](./folder-sync.md)、[`server-sync.md`](./server-sync.md)）。
  反映はドキュメントを書いてから署名の記録を足すので、ドキュメントの先頭と署名の記録を組で読むときは
  反映を止める（`AutomergeSyncProcessor::hold`）
- **同じドキュメントの後の変更が反映済みの `failed` の行は戻せない**。
  代わりに [保存済みの内容で直す](#保存済みの内容で直す)

## 11. 実装参照

| 役割 | 場所 |
| --- | --- |
| テーブルとマイグレーション | `crates/infrastructure/flequit-infrastructure-sqlite/src/migrator/m20260920_000003_automerge_sync_queue.rs` |
| キューの SQLite リポジトリ | `crates/infrastructure/flequit-infrastructure-sqlite/src/infrastructure/automerge_sync_queue.rs` |
| 変更の型 | `crates/infrastructure/flequit-infrastructure/src/automerge_sync/change.rs` |
| Automerge への適用 | `crates/infrastructure/flequit-infrastructure/src/automerge_sync/apply.rs` |
| トランザクションとキュー登録 | `crates/infrastructure/flequit-infrastructure/src/automerge_sync/queue.rs` |
| ワーカー・再試行・掃除・再投入 | `crates/infrastructure/flequit-infrastructure/src/automerge_sync/worker.rs` |
| 保存済みの内容で直す | `crates/infrastructure/flequit-infrastructure/src/automerge_sync/repair.rs`、`crates/infrastructure/flequit-infrastructure-automerge/src/infrastructure/mirror.rs` |
| 診断の Port と実装 | `crates/client/flequit-core/src/ports/infrastructure_repositories.rs` の `SyncDiagnosticsPort`、`crates/infrastructure/flequit-infrastructure/src/infrastructure_repositories/sync_diagnostics.rs` |
| 診断画面 | `crates/client/flequit-ui/ui/views/settings/data-sync-settings.slint`、`crates/client/flequit-ui/src/viewmodels/app/sync_diagnostics.rs` |
| 削除と復元 | `crates/infrastructure/flequit-infrastructure/src/infrastructure_repositories/transaction/` |
| 起動と停止（Automerge-Repo の停止を含む） | `crates/client/flequit-app/src/lib.rs` の `run()` |
| バックグラウンド移行時の反映 | `crates/client/flequit-app/src/automerge_sync.rs` |
| 統合テスト | `crates/infrastructure/flequit-infrastructure/tests/automerge_sync_queue.rs` |

## 12. 以前の方式との違い

| 項目 | 以前 | 同期キュー |
| --- | --- | --- |
| 保存・更新 | SQLite と Automerge に順に書き込み、両方を待つ | SQLite + キューをコミットして戻る |
| 削除 | SQLite のトランザクション内で Automerge を更新。失敗時はスナップショットから復元 | SQLite の削除と論理削除のキュー登録を 1 トランザクションで確定 |
| 原子性 | SQLite と Automerge がずれる可能性があった（保存・更新） | SQLite とキューは常に一致。Automerge は結果整合 |
| Automerge の失敗 | 操作自体が失敗 | 操作は成功し、ワーカーが再試行する |
| タグブックマーク | Service が SQLite と Automerge を別々に呼ぶ | `TagBookmarkRepositoryPort` 1 つ。Automerge はキュー経由 |
| 復元 | Facade が Automerge と SQLite を直接操作 | `TransactionalRestorePort` に委譲。読み取りバリアを挟む |
