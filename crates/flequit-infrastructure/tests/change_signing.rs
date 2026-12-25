//! 署名の鍵の作成と、同期キューのワーカーが反映した変更への署名の統合テスト
//!
//! 設計: `docs/ja/develop/design/data/change-signatures.md`

use std::collections::HashMap;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use flequit_core::facades::{account_facades, initialization_facades};
use flequit_core::ports::signing::SecretStore;
use flequit_infrastructure::{InfrastructureRepositories, UnifiedConfig};
use flequit_infrastructure_automerge::infrastructure::document_manager::DocumentType;
use flequit_infrastructure_automerge::signatures::{
    KeyEntry, KeyId, KeyList, RecordKind, SecretKey, SignatureLog, SignedDocumentId, authenticate,
    signatures_dir,
};
use flequit_model::types::id_types::UserId;
use flequit_repository::repositories::base_repository_trait::Repository;
use flequit_testing::TestPathGenerator;
use flequit_types::errors::service_error::ServiceError;

type TestResult = Result<(), Box<dyn Error>>;

/// OS の資格情報ストアの代わり（テスト用にメモリだけに置く）
#[derive(Default)]
struct MemoryStore(Mutex<HashMap<String, Vec<u8>>>);

impl SecretStore for MemoryStore {
    fn read_secret(&self, name: &str) -> Result<Option<Vec<u8>>, String> {
        Ok(self.0.lock().unwrap().get(name).cloned())
    }

    fn write_secret(&self, name: &str, secret: &[u8]) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .insert(name.to_string(), secret.to_vec());
        Ok(())
    }
    fn delete_secret(&self, name: &str) -> Result<(), String> {
        self.0.lock().unwrap().remove(name);
        Ok(())
    }
}

fn test_dir(case: &str) -> Result<PathBuf, Box<dyn Error>> {
    let dir = TestPathGenerator::generate_test_dir(file!(), case);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

async fn open(dir: &Path) -> Result<(InfrastructureRepositories, PathBuf), Box<dyn Error>> {
    let automerge_dir = TestPathGenerator::create_automerge_dir(dir)?;
    let config = UnifiedConfig::new(true, true, true)
        .with_storage_paths(dir.join("flequit.sqlite"), automerge_dir.clone());
    Ok((
        InfrastructureRepositories::setup_with_sqlite_and_automerge(config).await?,
        automerge_dir,
    ))
}

async fn primary_user(repositories: &InfrastructureRepositories) -> Result<UserId, Box<dyn Error>> {
    Ok(initialization_facades::load_current_account(repositories)
        .await?
        .expect("an account")
        .users[0]
        .user_id)
}

async fn process(repositories: &InfrastructureRepositories) -> TestResult {
    repositories
        .automerge_sync()
        .expect("Automerge storage is on")
        .process_pending()
        .await?;
    Ok(())
}

#[tokio::test]
async fn setting_up_keys_stores_the_device_key_and_signs_later_changes() -> TestResult {
    let (repositories, automerge_dir) = open(&test_dir("set_up")?).await?;
    let store = MemoryStore::default();
    let user_id = primary_user(&repositories).await?;
    process(&repositories).await?;

    assert_eq!(
        account_facades::signing_status(&repositories)
            .await?
            .fingerprint,
        None
    );
    let setup = account_facades::set_up_signing(&repositories, &store).await?;
    assert_eq!(setup.recovery_code.replace('-', "").len(), 52);
    assert_eq!(
        account_facades::signing_status(&repositories)
            .await?
            .fingerprint,
        Some(setup.fingerprint.clone())
    );
    let secrets: Vec<_> = store.0.lock().unwrap().values().cloned().collect();
    assert_eq!(secrets.len(), 2, "the device key and its receive key");

    // 鍵を作った後の変更（表示名の変更 → プロフィールの文書）は署名される
    account_facades::rename_registered_user(&repositories, &user_id, "Alice").await?;
    process(&repositories).await?;

    let user = repositories
        .users
        .find_by_id(&user_id)
        .await?
        .expect("user");
    for secret in secrets {
        let key = SecretKey::from_bytes(&secret.try_into().unwrap());
        assert_ne!(
            Some(key.key_id().to_hex()),
            user.signing_root,
            "the recovery key is not stored"
        );
    }
    let entries: Vec<KeyEntry> = user
        .signing_keys
        .iter()
        .map(|entry| KeyEntry::from_json(entry))
        .collect::<Result<_, _>>()?;
    let list = KeyList::evaluate(
        user_id,
        KeyId::from_hex(user.signing_root.as_deref().expect("root"))?,
        &entries,
    );
    let filename = DocumentType::Profile(user_id).filename();
    let dir = signatures_dir(&automerge_dir, &filename);
    let logs: Vec<_> = SignatureLog::list(&dir)?
        .into_iter()
        .map(|log| Ok((log.key, log.read()?)))
        .collect::<Result<_, Box<dyn Error>>>()?;
    assert_eq!(logs.len(), 1, "one device, one log");
    let kinds: Vec<RecordKind> = logs[0].1.iter().map(|record| record.kind).collect();
    assert_eq!(
        kinds.first(),
        Some(&RecordKind::Adopt),
        "earlier changes are adopted first"
    );
    assert!(kinds.contains(&RecordKind::Changes), "the rename is signed");

    let result = authenticate(SignedDocumentId::for_filename(&filename), &logs, &[list]);
    assert!(
        result
            .claims
            .values()
            .all(|claims| claims.iter().any(|claim| claim.user == user_id)),
        "every signed change is attributed to this user"
    );
    assert!(!result.claims.is_empty());
    Ok(())
}

#[tokio::test]
async fn keys_are_made_once_and_reactivated_after_a_restart() -> TestResult {
    let dir = test_dir("restart")?;
    let store = MemoryStore::default();
    {
        let (repositories, _) = open(&dir).await?;
        account_facades::set_up_signing(&repositories, &store).await?;
        assert!(matches!(
            account_facades::set_up_signing(&repositories, &store).await,
            Err(ServiceError::ValidationError(_))
        ));
    }
    let (repositories, _) = open(&dir).await?;
    assert!(account_facades::activate_signing(&repositories, &store).await?);
    assert!(
        !account_facades::activate_signing(&repositories, &MemoryStore::default()).await?,
        "without the device key in the store, nothing is signed"
    );
    Ok(())
}
