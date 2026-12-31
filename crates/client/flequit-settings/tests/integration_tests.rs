//! 統合テスト

use flequit_settings::{
    CustomDueFilter, CustomDueUnit, PartialSettings, Settings, SettingsManager,
};
use flequit_testing::TestPathGenerator;
use tracing::info;

#[test]
fn test_config_manager_creation() {
    // プロジェクトルール準拠のテストディレクトリを作成
    let test_dir = TestPathGenerator::generate_test_dir(file!(), "test_config_manager_creation");

    let config_manager = SettingsManager::new(&test_dir);
    assert!(config_manager.is_ok());
    assert_eq!(
        config_manager.unwrap().get_settings_path(),
        &test_dir.join("settings.yml")
    );
}

#[test]
fn test_default_settings() {
    let settings = Settings::default();

    assert_eq!(settings.theme, "system");
    assert_eq!(settings.language, "ja");
    assert_eq!(settings.font_size, 13);
    assert_eq!(settings.week_start, "sunday");
    assert!(!settings.vim_mode);
    assert_eq!(settings.timezone, "Asia/Tokyo");
    assert!(settings.custom_due_filters.is_empty());
    assert_eq!(settings.due_date_buttons.len(), 9);
}

#[test]
fn test_settings_serialization() {
    let settings = Settings::default();

    // YAMLにシリアライズ
    let yaml_str = serde_yaml::to_string(&settings).unwrap();
    assert!(yaml_str.contains("theme: system"));
    assert!(yaml_str.contains("language: ja"));

    // YAMLからデシリアライズ
    let deserialized: Settings = serde_yaml::from_str(&yaml_str).unwrap();
    assert_eq!(deserialized.theme, settings.theme);
    assert_eq!(deserialized.language, settings.language);
}

#[test]
fn reminder_defaults_distinguish_missing_from_explicitly_empty_settings() {
    let mut yaml = serde_yaml::to_value(Settings::default()).unwrap();
    yaml.as_mapping_mut()
        .unwrap()
        .remove(serde_yaml::Value::String("reminderPresets".into()));
    let legacy: Settings = serde_yaml::from_value(yaml.clone()).unwrap();
    assert_eq!(
        legacy.reminder_presets,
        Settings::default().reminder_presets
    );
    yaml["reminderPresets"] = serde_yaml::Value::Sequence(vec![]);
    assert!(
        serde_yaml::from_value::<Settings>(yaml)
            .unwrap()
            .reminder_presets
            .is_empty()
    );
    let partial: PartialSettings = serde_yaml::from_str("theme: dark").unwrap();
    assert!(partial.reminder_presets.is_none());
    let snake_case = serde_yaml::to_string(&legacy)
        .unwrap()
        .replace("reminderPresets:", "reminder_presets:");
    assert_eq!(
        serde_yaml::from_str::<Settings>(&snake_case)
            .unwrap()
            .reminder_presets,
        legacy.reminder_presets
    );
}

#[test]
fn invalid_reminder_presets_are_rejected_before_saving() {
    use flequit_settings::validation::SettingsValidator;
    use flequit_settings::{ReminderPreset, SettingsReminderUnit};
    for presets in [
        vec![ReminderPreset::new(0, SettingsReminderUnit::Minute)],
        vec![ReminderPreset::new(3651, SettingsReminderUnit::Day)],
        vec![ReminderPreset::new(1, SettingsReminderUnit::Hour); 21],
    ] {
        let settings = Settings {
            reminder_presets: presets,
            ..Settings::default()
        };
        assert!(SettingsValidator::validate(&settings).is_err());
    }
}

#[tokio::test]
async fn reminder_presets_persist_through_partial_updates() {
    use flequit_settings::{ReminderPreset, SettingsReminderUnit};
    let test_dir = TestPathGenerator::generate_test_dir(file!(), "reminder_presets_persist");
    let manager = SettingsManager::new(test_dir).unwrap();
    let presets = vec![ReminderPreset::new(2, SettingsReminderUnit::Hour)];
    manager
        .update_settings_partially(&PartialSettings {
            reminder_presets: Some(presets.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        manager.load_settings().await.unwrap().reminder_presets,
        presets
    );
    manager
        .update_settings_partially(&PartialSettings {
            reminder_presets: Some(vec![]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(
        manager
            .load_settings()
            .await
            .unwrap()
            .reminder_presets
            .is_empty()
    );
}

/// 旧 Tauri 版が書いた `settings.yml` をそのまま読み込めること。
///
/// 設定ファイルのパスは旧実装と同一なので、旧アプリを使っていた環境では
/// この形式のファイルが残っている。読めないと起動できない。
#[test]
fn test_load_legacy_tauri_settings_file() {
    // 旧 varubogu/flequit が実際に出力していた内容。
    let yaml_str = "\
theme: dark
language: ja
font: system
fontSize: 14
fontColor: '#000000'
backgroundColor: '#FFFFFF'
weekStart: monday
timezone: Asia/Tokyo
customDueDays:
- 1
- 7
- 30
datetimeFormat:
  id: ''
  name: ''
  format: ''
  group: default
  order: 0
datetimeFormats: []
timeLabels: []
dueDateButtons: []
viewItems: []
";

    let settings: Settings = serde_yaml::from_str(yaml_str).unwrap();

    assert_eq!(settings.theme, "dark");
    assert_eq!(settings.font_size, 14);
    assert_eq!(settings.font_color, "#000000");
    assert_eq!(settings.background_color, "#FFFFFF");
    assert_eq!(settings.week_start, "monday");
    assert!(!settings.vim_mode);
    assert!(!settings.app_lock);
    // 旧形式の日数配列は「日」単位のフィルタとして読む。
    assert_eq!(
        settings.custom_due_filters,
        [
            CustomDueFilter::days(1),
            CustomDueFilter::days(7),
            CustomDueFilter::days(30),
        ]
    );
    // 旧実装に無かった項目はデフォルトで補われる。
    assert!(settings.custom_recurrence_presets.is_empty());
}

/// snake_case で書かれた設定ファイルも alias 経由で読めること。
#[test]
fn test_load_snake_case_settings_file() {
    let yaml_str = serde_yaml::to_string(&Settings::default())
        .unwrap()
        .replace("fontSize:", "font_size:")
        .replace("fontColor:", "font_color:")
        .replace("backgroundColor:", "background_color:")
        .replace("weekStart:", "week_start:")
        .replace("vimMode:", "vim_mode:")
        .replace("dueDateButtons:", "due_date_buttons:")
        .replace("viewItems:", "view_items:");

    let settings: Settings = serde_yaml::from_str(&yaml_str).unwrap();

    assert_eq!(settings.font_size, 13);
    assert_eq!(settings.week_start, "sunday");
    assert!(!settings.vim_mode);
    assert_eq!(settings.due_date_buttons.len(), 9);
}

/// 書き出しは旧実装と同じ camelCase であること。
#[test]
fn test_settings_are_written_in_camel_case() {
    let yaml_str = serde_yaml::to_string(&Settings::default()).unwrap();

    assert!(yaml_str.contains("fontSize:"));
    assert!(yaml_str.contains("backgroundColor:"));
    assert!(yaml_str.contains("weekStart:"));
    assert!(yaml_str.contains("vimMode:"));
    assert!(yaml_str.contains("appLock: false"));
    assert!(!yaml_str.contains("font_size:"));
}

#[tokio::test]
async fn test_auto_create_config_file() {
    // プロジェクトルール準拠のテストディレクトリを作成
    let test_dir = TestPathGenerator::generate_test_dir(file!(), "test_auto_create_config_file");
    std::fs::create_dir_all(&test_dir).unwrap();
    let test_settings_path = test_dir.join("test_auto_create.yml");
    info!("Test settings path: {}", test_settings_path.display());

    // SettingsManagerをテスト用メソッドで作成（設定ディレクトリの自動作成を回避）
    let config_manager = SettingsManager::new_with_path(test_settings_path.clone());

    // 初期状態では設定ファイルが存在しない
    assert!(
        !config_manager.settings_exists(),
        "初期状態では設定ファイルは存在しないはず"
    );

    // load_settingsを呼び出すと自動的に設定ファイルが作成される
    let settings = config_manager.load_settings().await.unwrap();

    // デフォルト値が取得できることを確認
    assert_eq!(settings.theme, "system");
    assert_eq!(settings.language, "ja");
    assert_eq!(settings.font_size, 13);

    // 設定ファイルが作成されていることを確認
    assert!(
        config_manager.settings_exists(),
        "load_settings後は設定ファイルが存在するはず"
    );
    assert!(
        config_manager.get_settings_path().exists(),
        "設定ファイルが実際に存在するはず"
    );

    // 作成されたファイルを再読み込みして同じ内容が得られることを確認
    let reloaded_settings = config_manager.load_settings().await.unwrap();
    assert_eq!(reloaded_settings.theme, settings.theme);
    assert_eq!(reloaded_settings.language, settings.language);
    assert_eq!(reloaded_settings.font_size, settings.font_size);
}

#[tokio::test]
async fn test_config_file_with_folder_creation() {
    // プロジェクトルール準拠のテストディレクトリを作成
    let test_dir =
        TestPathGenerator::generate_test_dir(file!(), "test_config_file_with_folder_creation");
    let test_config_dir = test_dir.join("config_test_dir");
    let test_settings_path = test_config_dir.join("test_folder_create.yml");

    // SettingsManagerをテスト用メソッドで作成
    let settings_manager = SettingsManager::new_with_path(test_settings_path.clone());

    // 設定ディレクトリとファイルが存在しないことを確認
    let config_path = settings_manager.get_settings_path();
    let config_dir = config_path.parent().unwrap();

    assert!(
        !config_dir.exists(),
        "初期状態では設定ディレクトリは存在しないはず"
    );
    assert!(
        !config_path.exists(),
        "初期状態では設定ファイルは存在しないはず"
    );

    // load_settingsを呼び出すと、ディレクトリとファイルの両方が作成される
    let settings = settings_manager.load_settings().await.unwrap();

    // ディレクトリが作成されていることを確認
    assert!(config_dir.exists(), "設定ディレクトリが作成されているはず");
    assert!(
        config_dir.is_dir(),
        "設定ディレクトリがディレクトリであるはず"
    );

    // ファイルが作成されていることを確認
    assert!(config_path.exists(), "設定ファイルが作成されているはず");
    assert!(config_path.is_file(), "設定ファイルがファイルであるはず");

    // デフォルト設定が正しく保存されていることを確認
    assert_eq!(settings.theme, "system");
    assert_eq!(settings.language, "ja");
}

#[tokio::test]
async fn test_partial_settings_update() {
    // プロジェクトルール準拠のテストディレクトリを作成
    let test_dir = TestPathGenerator::generate_test_dir(file!(), "test_partial_settings_update");
    std::fs::create_dir_all(&test_dir).unwrap();
    let test_settings_path = test_dir.join("partial_update_test.yml");

    // SettingsManagerをテスト用メソッドで作成
    let settings_manager = SettingsManager::new_with_path(test_settings_path.clone());

    // デフォルト設定をロード
    let original_settings = settings_manager.load_settings().await.unwrap();
    assert_eq!(original_settings.theme, "system");
    assert_eq!(original_settings.language, "ja");
    assert_eq!(original_settings.font_size, 13);

    // 部分的な設定更新を実行
    let partial_settings = PartialSettings {
        theme: Some("dark".to_string()),
        font_size: Some(16),
        ..Default::default()
    };

    let updated_settings = settings_manager
        .update_settings_partially(&partial_settings)
        .await
        .unwrap();

    // 更新された値を確認
    assert_eq!(updated_settings.theme, "dark");
    assert_eq!(updated_settings.font_size, 16);
    // 更新されていない値はそのまま保持されている
    assert_eq!(updated_settings.language, "ja");
    assert_eq!(updated_settings.week_start, "sunday");
    assert_eq!(updated_settings.timezone, "Asia/Tokyo");

    // ファイルから再読み込みして永続化されていることを確認
    let reloaded_settings = settings_manager.load_settings().await.unwrap();
    assert_eq!(reloaded_settings.theme, "dark");
    assert_eq!(reloaded_settings.font_size, 16);
    assert_eq!(reloaded_settings.language, "ja");
}

#[tokio::test]
async fn test_partial_settings_empty_update() {
    // プロジェクトルール準拠のテストディレクトリを作成
    let test_dir =
        TestPathGenerator::generate_test_dir(file!(), "test_partial_settings_empty_update");
    std::fs::create_dir_all(&test_dir).unwrap();
    let test_settings_path = test_dir.join("empty_partial_test.yml");

    let settings_manager = SettingsManager::new_with_path(test_settings_path.clone());

    // デフォルト設定をロード
    let original_settings = settings_manager.load_settings().await.unwrap();

    // 空の部分更新を実行（すべてのフィールドがNone）
    let empty_partial = PartialSettings::default();
    let updated_settings = settings_manager
        .update_settings_partially(&empty_partial)
        .await
        .unwrap();

    // 設定が変更されていないことを確認
    assert_eq!(updated_settings.theme, original_settings.theme);
    assert_eq!(updated_settings.language, original_settings.language);
    assert_eq!(updated_settings.font_size, original_settings.font_size);
    assert_eq!(updated_settings.week_start, original_settings.week_start);
    assert_eq!(updated_settings.timezone, original_settings.timezone);
}

#[tokio::test]
async fn test_partial_settings_array_fields() {
    // プロジェクトルール準拠のテストディレクトリを作成
    let test_dir =
        TestPathGenerator::generate_test_dir(file!(), "test_partial_settings_array_fields");
    std::fs::create_dir_all(&test_dir).unwrap();
    let test_settings_path = test_dir.join("array_fields_test.yml");

    let settings_manager = SettingsManager::new_with_path(test_settings_path.clone());

    // デフォルト設定をロード
    let original_settings = settings_manager.load_settings().await.unwrap();
    assert!(original_settings.custom_due_filters.is_empty());

    // 配列フィールドの部分更新
    let partial_settings = PartialSettings {
        custom_due_filters: Some(vec![
            CustomDueFilter::new(10, CustomDueUnit::Minute),
            CustomDueFilter::new(1, CustomDueUnit::Hour),
            CustomDueFilter::days(5),
        ]),
        ..Default::default()
    };

    let updated_settings = settings_manager
        .update_settings_partially(&partial_settings)
        .await
        .unwrap();

    // 配列が更新されていることを確認
    assert_eq!(
        updated_settings.custom_due_filters,
        vec![
            CustomDueFilter::new(10, CustomDueUnit::Minute),
            CustomDueFilter::new(1, CustomDueUnit::Hour),
            CustomDueFilter::days(5),
        ]
    );
    // 他のフィールドは変更されていない
    assert_eq!(updated_settings.theme, original_settings.theme);
    assert_eq!(updated_settings.language, original_settings.language);
}

#[cfg(test)]
mod validation_tests {
    use flequit_settings::Settings;
    use flequit_settings::validation::SettingsValidator;

    #[test]
    fn test_valid_settings() {
        let settings = Settings::default();
        assert!(SettingsValidator::validate(&settings).is_ok());
    }

    #[test]
    fn test_invalid_theme() {
        let settings = Settings {
            theme: "invalid_theme".to_string(),
            ..Settings::default()
        };

        let result = SettingsValidator::validate(&settings);
        assert!(result.is_err());
    }

    #[test]
    fn test_invalid_font_size() {
        let settings = Settings {
            font_size: 100, // 範囲外
            ..Settings::default()
        };

        let result = SettingsValidator::validate(&settings);
        assert!(result.is_err());
    }

    #[test]
    fn test_invalid_week_start() {
        let settings = Settings {
            week_start: "invalid_day".to_string(),
            ..Settings::default()
        };

        let result = SettingsValidator::validate(&settings);
        assert!(result.is_err());
    }
}
