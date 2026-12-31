# プラットフォーム抽象化設計

Flequit は Windows / macOS / Linux / Android / iOS を単一コードベースで対応する。
OS ごとに可否と実装が異なる機能は **`flequit-platform` クレート** に隔離し、
他のクレートからは条件コンパイルを排除する。

> 実装の正本は `crates/client/flequit-platform/` を参照。

## 設計原則

1. **`#[cfg(target_os = ...)]` は `flequit-platform` の内部にのみ書く**
   - UI・ViewModel・core・infrastructure に条件コンパイルを漏らさない
   - CI で `flequit-ui` / `flequit-core` 配下の `cfg(target_os)` を検出して失敗させる
2. **未対応機能はエラーではなく Capability で表現する**
   - 「呼んでみたら失敗した」ではなく「呼ぶ前に対応可否がわかる」形にする
   - UI は非対応機能のメニュー項目自体を表示しない
3. **インターフェースは全プラットフォーム共通**
   - 呼び出し側のコードがプラットフォームで分岐しないこと
4. **テスト可能にする**
   - trait として定義し、テストではモック実装を注入できるようにする

## モジュール構成

```text
crates/client/flequit-platform/src/
├── lib.rs
├── capability.rs        # Capability の定義と問い合わせ
├── paths.rs             # ディレクトリ解決
├── notification.rs      # ローカル通知
├── file_dialog.rs       # ファイル選択
├── folder_store.rs      # パスの無いフォルダの読み書き
├── login.rs             # ログイン画面から戻ったアドレスの受け取り
├── user_verification.rs # OS による本人確認の結果
├── theme.rs             # OS 配色と変更通知の共通型
├── lifecycle.rs         # サスペンド/レジュームの購読
├── error.rs
└── platform/
    ├── mod.rs           # cfg による実装の切替（ここだけが cfg を持つ）
    ├── desktop/         # Windows / macOS / Linux
    ├── android/
    └── ios/
```

## Capability

実行時に機能の可否を問い合わせる。UI はこれを見て項目を出し分ける。

| Capability | Desktop | Android | iOS | 用途 |
| --- | --- | --- | --- | --- |
| `SystemTray` | ✅ | ❌ | ❌ | トレイ常駐・クイック追加 |
| `GlobalHotkey` | ✅ | ❌ | ❌ | グローバルショートカット |
| `MultiWindow` | ✅ | ❌ | ❌ | 別ウィンドウでのタスク詳細 |
| `OsTrash` | ✅ | ❌ | ❌ | 完全削除時の OS ゴミ箱への移動 |
| `ArbitraryFilePath` | ✅ | ❌ | ❌ | 任意パスへのエクスポート |
| `FolderPicker` | ✅ | ✅ | ✅ | 同期フォルダ、共有フォルダ |
| `LocalNotification` | ✅ | ✅ | ✅ | リマインダー |
| `FilePicker` | ✅ | ✅ | ✅ | インポート/エクスポート、アイコン選択 |
| `BackgroundSync` | ✅ | ⚠️ 制限あり | ⚠️ 制限あり | バックグラウンド同期 |
| `BrowserLogin` | ✅ | ✅ | ✅ | 同期サーバへのブラウザでのログイン（[ログイン画面から戻る](#ログイン画面から戻る)） |
| `OsAuthentication` | ⚠️ Windows / macOS で、設定済みのとき | ⚠️ 画面ロックがあるとき | ⚠️ パスコードがあるとき | アプリロック（[OS 認証](#os-認証アプリロック)） |
| `ServerStorage` | ❌ | ❌ | ❌ | Web だけ。すべてをサーバに置き、端末に残さない（[`web-app.md`](../data/web-app.md)） |
| `CopyButton` | ❌ | ❌ | ❌ | Web だけ。読み取り専用の欄からコピーできないので、コピーのボタン（`Platform::copy_text`）を出す |

`⚠️` はプラットフォームの制約下でのみ動作することを示す。
モバイルの OS はバックグラウンド実行を任意のタイミングで打ち切るため、
同期処理は中断されうる前提で設計する。

### 問い合わせ

`Platform::capabilities()` が `Capabilities` を返し、
UI は `capabilities.has(Capability::SystemTray)` の形で判定する。
判定結果は起動時に Slint の global へ流し込み、`.slint` 側では
`Capabilities.system-tray` のような `bool` プロパティとして参照する。

## ディレクトリ解決

すべてのファイル I/O は `flequit-platform::paths` が返すパスを起点にする。
パスをハードコードしてはならない。

| 種別 | 用途 | Desktop | Android | iOS |
| --- | --- | --- | --- | --- |
| `data_dir()` | SQLite DB、Automerge ファイル | `directories` の data local dir | アプリ内部ストレージ | `Application Support` |
| `config_dir()` | 設定ファイル | `directories` の config dir | 内部ストレージ配下 `config/` | `Application Support/config` |
| `cache_dir()` | 一時ファイル | `directories` の cache dir | `getCacheDir()` | `Caches` |
| `log_dir()` | ログファイル | data dir 配下 `logs/` | 内部ストレージ配下 `logs/` | `Caches/logs` |

モバイルではすべてアプリサンドボックス内に配置し、外部ストレージを既定で使わない。

## ローカル通知

リマインダー機能で使用する。

| 項目 | 内容 |
| --- | --- |
| インターフェース | 即時通知 `notify`、予約 `schedule_notification`、取消 `cancel_notification`、予約の総入れ替え `replace_scheduled_notifications` |
| Desktop | `notify-rust` |
| Android | 通知チャネル + `NotificationManager`、予約は `AlarmManager` + `BroadcastReceiver` |
| iOS | `UNUserNotificationCenter` |

- モバイルは **実行時に通知許可を要求** する必要がある。
  `request_permission()` を用意し、初回リマインダー設定時に呼ぶ
- 許可されなかった場合は設定画面に理由と再要求導線を表示する
- デスクトップ版はプラットフォーム層が予約タイマーを所有し、起動時に保存済みの
  未来のリマインダーを再登録する。アプリ終了中に到来した通知は次回起動時に送らない
- iOS は `UNUserNotificationCenter` に登録するため、アプリが停止していても発火する
- Android は `AlarmManager` に登録するため、OS がプロセスを破棄した後も発火する
  （[Android の予約通知](#android-の予約通知)）
- モバイルの予約はプロセスより長く残る。ほかの端末で消したタスクが鳴らないよう、起動時と
  `Suspend` / `Resume` のときに、保存済みのデータから作った一覧を
  `replace_scheduled_notifications` で渡し、一覧にない予約を取り消す。Android は保存した一覧ごと
  置き換え、iOS は `UNUserNotificationCenter` に残っている予約と比べて取り消す
- 取り消しはアプリが動いたときに行うため、ほかの端末で消してから一度もこの端末のアプリが同期して
  いなければ、その通知は届く
- Android の通知許可要求は結果が `Activity.onRequestPermissionsResult` に届くため、
  `request_notification_permission()` はダイアログを出した直後の状態を返す。
  呼び出し側はダイアログが閉じたあとに再度問い合わせる

### Android の予約通知

発火時はプロセスごと起動し直され、`Activity` も Rust のライブラリもない。そのため、予約の保存と
表示は Java 側（`mobile/android/app/src/main/java/com/varubogu/flequit/`）だけで完結させる。

| ファイル | 役割 |
| --- | --- |
| `Reminders.java` | 予約の一覧をアプリ専用の `SharedPreferences` に保存し、アラームの登録と通知の表示を行う |
| `ReminderReceiver.java` | アラームの発火、再起動、アプリの更新、正確なアラームの許可の変更を受け取る |
| `FlequitActivity.java` | Rust からの呼び出し口（ネイティブスレッドからはアプリのクラスを探せないため） |

- 登録するアラームは、最も早い予約の 1 つだけ。発火したら次を登録する。アプリごとのアラーム数に
  上限があり、再起動ですべて消えるので、保存した一覧を正とする
- 端末の電源が切れていた間などに時刻を過ぎた予約は、次に動いたとき（再起動の後やアプリの起動時）に
  表示する。デスクトップと違い、過ぎた予約も捨てない
- 通知を押すとアプリを開く。該当タスクへの移動はしない
- 設定からアプリを強制停止すると、次にアプリを開くまで通知は届かない（OS の仕様）
- 時刻どおりに鳴らすには「正確なアラーム」の権限が要る。Android 13 以降は `USE_EXACT_ALARM`、
  Android 12 は `SCHEDULE_EXACT_ALARM` を宣言し、どちらもインストール時に許可される。許可が
  ないときは `setAndAllowWhileIdle` で登録し、最大 1 時間ほど遅れることがある
- **Google Play で公開する前に見直す**: `USE_EXACT_ALARM` を使えるのは、アラーム・タイマーと、
  予定を通知するカレンダーのアプリだけ
  （[ポリシー](https://support.google.com/googleplay/android-developer/answer/16558241)）。
  認められないときは `SCHEDULE_EXACT_ALARM` だけにし、設定画面で許可を求める導線を足す

## ファイル選択

| 項目 | 内容 |
| --- | --- |
| インターフェース | `pick_file(filter) -> Option<FileHandle>` / `save_file(suggested_name) -> Option<FileHandle>` |
| Desktop | `rfd` |
| Android | Storage Access Framework（`ACTION_OPEN_DOCUMENT`） |
| iOS | `UIDocumentPickerViewController` |

**重要**: モバイルでは選択結果が「パス」ではなく「URI / セキュリティスコープ付きハンドル」になる。
そのため戻り値は `PathBuf` ではなく `FileHandle` 抽象とし、
読み書きは `FileHandle::read()` / `FileHandle::write()` を通す。

## 外部アプリ起動

| 項目 | 内容 |
| --- | --- |
| インターフェース | `open_url(url)` / `open_path(path)` |
| Desktop | `opener` |
| Android | `Intent.ACTION_VIEW` |
| iOS | `UIApplication.open` |

## ログイン画面から戻る

ブラウザでのログイン（[`authentication.md`](../data/authentication.md#アプリへの戻り方rfc-8252)）の答えを受け取る。
モバイルではブラウザが前面にある間、アプリの待ち受けが動く保証がないため、OS がアドレスをアプリへ渡す仕組みを使う。

| 項目 | Desktop | Android | iOS |
| --- | --- | --- | --- |
| `login_redirect()` | `None`（呼び出し側がループバックで待つ） | `com.varubogu.flequit:/callback` | 同左 |
| `open_login(page)` | 使わない（`open_url` で開く） | `ACTION_VIEW` で開き、`onNewIntent` に届く | `ASWebAuthenticationSession` |
| 画面を閉じたとき | 分からない | 分からない（アプリの「キャンセル」でやめる） | 待つのをやめる |

- `open_login` は届いたアドレスを順に返すだけで、中身を確かめない。Android ではほかのアプリも同じアドレスを開けるので、
  呼び出し側が自分のログインの答えかを確かめ、違えば次を待つ
- スキームは `login.rs`、`AndroidManifest.xml`、`FlequitBridge.swift`、サーバ（`pages.rs`）の 4 か所にある。**必ず揃えて変更する**

`device_name()` は端末の名前（Android は機種名、iOS は `UIDevice.name`）を返す。サーバの端末の一覧と承認の画面に出す。

## システムテーマ

`Platform::system_theme()` で現在の OS 配色を取得し、
`Platform::subscribe_system_theme()` が返す `SystemThemeWatcher` で起動後の変更を受け取る。
ViewModel は監視を専用スレッドで行い、変更時だけ
`slint::Weak::upgrade_in_event_loop()` を通して `Theme.system-dark` を更新する。

| 項目 | Desktop | Android / iOS |
| --- | --- | --- |
| 配色検出 | `dark-light` | Slint の起動時配色を使用 |
| 起動後の変更通知 | `dark-light::Watcher` | Phase 2 でネイティブ API に接続 |

監視オブジェクトは `AppViewModel` が所有し、ウィンドウ終了時に停止してスレッドを回収する。
OS 固有型は `flequit-platform` の外へ公開しない。

## ライフサイクル

`lifecycle` モジュールがサスペンド/レジュームを購読可能にする。

| イベント | Desktop | Android | iOS |
| --- | --- | --- | --- |
| `Suspend` | ウィンドウ最小化・非アクティブ | `onPause` | `applicationDidEnterBackground` |
| `Resume` | ウィンドウ復帰 | `onResume` | `applicationWillEnterForeground` |
| `LowMemory` | 発生しない | `onTrimMemory` | `didReceiveMemoryWarning` |

アプリ側の対応:

- `Suspend`: 未保存の変更をフラッシュし、同期タスクとタイマーを停止する
- `Resume`: データを再読込し、同期を再開する
- `LowMemory`: 非アクティブなプロジェクトの Automerge ドキュメントを解放する

**終了イベントに依存した保存処理を書いてはならない。**
モバイルの OS は予告なくプロセスを破棄する。

`Platform::subscribe_lifecycle(observer)` で購読する。`LifecycleHub` が
オブザーバを **弱参照** で保持するので、呼び出し側が `Arc` を落とせば購読も切れる。
デスクトップは `PlatformError::Unsupported` を返す（デスクトップのプロセスは
ユーザーの与り知らぬところで停止されないため、反応すべき遷移が無い）。

イベントは OS のスレッドから届く。オブザーバから Slint を直接触ってはならず、
`upgrade_in_event_loop()` を経由する。

## ネイティブブリッジ

Android の SAF とライフサイクル、iOS の UIKit 全般は、結果が呼び出し元ではなく
`Activity` / デリゲートに届くため Rust だけでは完結しない。それぞれ薄いグルーを
アプリ側に置く。

| OS | グル― | 役割 |
| --- | --- | --- |
| Android | `mobile/android/app/src/main/java/com/varubogu/flequit/FlequitActivity.java` | `onActivityResult`・`onNewIntent`・本人確認の結果と `onPause`/`onResume`/`onTrimMemory` を JNI で Rust へ転送。予約通知と、選んだフォルダの読み書きの呼び出し口 |
| iOS | `mobile/ios/Sources/FlequitBridge.swift` | 通知・ドキュメントピッカー・URL 起動・本人確認・ライフサイクルを `@_cdecl` の C 関数として公開 |

- Android は `ndk-context` から `JavaVM` と `Activity` を取得するので、
  `flequit-app` からの初期化呼び出しは不要
- iOS は objc2 を使わず Swift 側に UIKit を寄せている。デリゲートと
  completion handler を Rust で組むと誤りが実行時まで出ないのに対し、Swift なら
  Xcode が型検査するため。加えてキーウィンドウはアプリターゲットからしか触れない
- Rust 側の `extern` 宣言とグルーの実装は**必ず対で変更する**

## ログ出力先

`flequit_platform::SystemLogWriter::current()` がプラットフォームのログシンクを返す。
`None` は「stderr が既に正しい出力先」という意味。

| プラットフォーム | 出力先 |
| --- | --- |
| Desktop | stderr（`None`） |
| Android | logcat（`__android_log_write`、タグ `flequit`） |
| iOS | stderr（`None`。Xcode のコンソールに出る） |
| Web | 開発者コンソール（`console.log`） |

`flequit-app` はこれをファイルシンクと並べて `tracing-subscriber` に渡す。
出力先の分岐は `cfg(target_os)` を要するため、この判断だけは
`flequit-platform` の中に置いている。

## 削除ファイルの扱い

`design/data/automerge-repo-dataflow.md` §6 の `.deleted/` フォルダ方式は
全プラットフォーム共通で動作する。その先の「完全削除」のみが分岐する。

| プラットフォーム | 完全削除の実装 |
| --- | --- |
| Desktop | `trash` クレートで OS ゴミ箱へ移動（`Capability::OsTrash`） |
| Android / iOS | ファイルを即時削除（OS ゴミ箱の概念がないため） |

## エラー処理

```text
PlatformError
├── Unsupported          # そのプラットフォームで機能自体が存在しない
├── PermissionDenied     # ユーザーが許可しなかった
├── Cancelled            # ユーザーがダイアログをキャンセルした
├── UserVerification     # OS の本人確認を開けなかった（本人でないという意味ではない）
└── Io(std::io::Error)
```

- `Unsupported` は「Capability を確認せずに呼んだ」というプログラミングエラーを示す。
  正常系で発生させない
- `Cancelled` はエラー表示せず、単に何もしない
- `PermissionDenied` はユーザーへ理由と再要求導線を提示する

## 資格情報ストアと OS 認証

署名の端末鍵、サーバのリフレッシュトークン、暗号化のマスター鍵の置き場所。各 OS での実体と Capability は
[認証方式](../data/authentication.md#プラットフォームに足すもの) を参照。

| 項目 | 内容 |
| --- | --- |
| インターフェース | `read_secret(name)` / `write_secret(name, secret)` / `delete_secret(name)` |
| Desktop | `keyring`（Windows 資格情報マネージャー / macOS キーチェーン / Linux Secret Service）。サービス名は `com.varubogu.flequit` |
| Android | Android Keystore の AES 鍵（エイリアス `com.varubogu.flequit.secrets`）で AES-GCM に封をし、アプリ内部の `files/secrets/{name}.sealed` に置く（JNI） |
| iOS | キーチェーンの汎用パスワード（サービス `com.varubogu.flequit`、`AfterFirstUnlockThisDeviceOnly`）。Swift ブリッジの `flequit_ios_{read,write,delete}_secret` |
| Web | 使わない（`Unsupported`）。秘密を持たないので `Capability::CredentialStore` を出さない |

Android / iOS は実機・シミュレータで動かしていない（クロスコンパイルの確認のみ）。

- 平文のファイルで代わりをしない。Linux で Secret Service が動いていないときなどは
  `PlatformError::CredentialStore` を返し、呼び出し側は秘密を使わずに続ける（署名なら、その端末では署名しない）

### OS 認証（アプリロック）

`verify_user(reason)` が OS の本人確認の画面を出し、答えを待つ。生体認証が使えないときは端末の PIN やパスワードで通る。
アプリはどれも受け取らない。ロックの動作は[認証方式](../data/authentication.md#起動時の追加の認証任意)を参照。

| OS | 実装 | `Capability::OsAuthentication` を出す条件 |
| --- | --- | --- |
| Windows | `UserConsentVerifier`（Windows Hello）。アプリのウィンドウを親にして、後ろに隠れるのを防ぐ | Windows Hello が設定済み |
| macOS | LocalAuthentication の `deviceOwnerAuthentication`（Touch ID かログインパスワード） | ログインパスワードがある |
| Linux | なし。どのデスクトップ環境でも使える共通の画面が無い | 出さない |
| Android | 11 以降は `BiometricPrompt`（生体認証か画面ロック）。10 以前は OS の画面ロックの確認画面 | 画面ロックがある |
| iOS | LocalAuthentication の `deviceOwnerAuthentication`（Face ID / Touch ID かパスコード） | パスコードがある |

| 結果（`UserVerification`） | 意味 |
| --- | --- |
| `Verified` | 本人と確かめた |
| `Refused` | 閉じた、または確かめられなかった |
| `NotSetUp` | 端末から PIN やパスワードが外されていて、確かめる手段が無い |

- 条件は起動時に 1 度だけ調べる。端末に PIN などを設定した後は、アプリを起動し直すと設定に項目が出る
- Android と iOS は、アプリが前面に来るまで画面を出すのを待つ。戻る途中に出すと OS に断られるため
- iOS は `NSFaceIDUsageDescription`（`mobile/ios/project.yml`）が無いと、Face ID を求めた時点で終了させられる
- Windows / macOS / Android / iOS とも、画面が実際に出るところは未確認（コンパイルの確認のみ。Swift は構文だけ）

## フォルダの選択

`pick_folder()` でフォルダを選ぶ（`Capability::FolderPicker`）。同期フォルダ
（[`folder-sync.md`](../data/folder-sync.md)）と、デスクトップではカレンダーへの書き出し
（[`calendar-export.md`](../data/calendar-export.md)）で使う。

| 項目 | Desktop | Android | iOS |
| --- | --- | --- | --- |
| 選び方 | `rfd` | `ACTION_OPEN_DOCUMENT_TREE` | `UIDocumentPickerViewController`（`.folder`） |
| 戻り値 | パス | ツリーの URI | `folder:{UUID}`（ブックマークは `UserDefaults` に置き、古くなったら作り直す） |
| `folder_store()` | `None`（パスで読み書きする） | `SyncFolders.java` | `FlequitBridge.swift` |

`folder_store()` が `Some` の端末では、戻り値はファイルシステムのパスではない。`FolderStore` の
`list` / `read` / `write` / `remove` で、フォルダからの相対パスを使って扱う。どれも別のアプリの返事を待つので
時間がかかる。画面に出す名前は `folder_name(folder)` で得る（参照はそのまま見せない）。

- Android はフォルダの中をパスで指せず、文書 ID を 1 段ずつ問い合わせる。ストレージのアプリが一覧を取得中と
  答えたら（`EXTRA_LOADING`）、終わるまで約 10 秒待つ。待っても終わらなければ失敗にする
- iOS は `NSFileCoordinator` を通す。クラウドにだけあるファイルはこのとき取得される。30 秒で諦める

デスクトップで選んだフォルダの中のファイルは `path_exists(path)` と `replace_file(path, contents)` で扱う。`replace_file` は
隣の一時ファイルに書いてから名前を変え、読む側に書きかけを見せない。どちらも `Capability::ArbitraryFilePath` のある
端末だけで、ほかは `Unsupported`。

## テスト方針

- `flequit-platform` は trait ベースで定義し、`MockPlatform` をテストで注入する
- ディレクトリ解決は `tempfile` を使ったテスト用実装に差し替える
- 各プラットフォーム固有実装は CI のクロスコンパイルでビルド確認する
  （実行はデスクトップと Android エミュレータ）
- **2026-09-08 時点で Android / iOS の実装は一度も実機・シミュレータで動いていない。**
  JNI のシグネチャも Swift ブリッジとの ABI も机上のもので、CI のクロスコンパイル
  以上の裏付けは無い

## 関連ドキュメント

- [全体アーキテクチャ](../architecture.md)
- [技術スタック](../tech-stack.md)
- [レスポンシブレイアウト](../ui/responsive-layout.md)
- [Automerge データフロー](../data/automerge-repo-dataflow.md)
- [デプロイメント](../deployment.md)
- [認証方式](../data/authentication.md)
