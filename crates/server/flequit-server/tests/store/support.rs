//! テストの登場人物と、データベースの用意

use automerge::{AutoCommit, ROOT, transaction::Transactable};
use flequit_infrastructure_automerge::signatures::{
    KeyEntry, KeyRole, RecordKind, SecretKey, SignatureRecord, SignedDocumentId,
};
use flequit_model::types::id_types::UserId;
use flequit_model::types::project_types::MemberRole;
use flequit_server::store::{PageLimit, PushOutcome, StorageKey, Store, StoreError};
use flequit_sync::{
    AccessList, AccessListDraft, AccessMember, ContentMode, DocumentKind, Item, Principal, SpaceId,
};
use sea_orm::{ConnectionTrait, Database};
use tempfile::TempDir;
use uuid::Uuid;

/// 同じテストを、SQLite と PostgreSQL のそれぞれで走らせる
macro_rules! on_both_databases {
    ($($name:ident),* $(,)?) => {
        mod sqlite {
            $(#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
            async fn $name() {
                let database = super::TestDatabase::sqlite().await;
                super::$name(&database).await;
                database.remove().await;
            })*
        }

        mod postgres {
            $(#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
            #[cfg_attr(
                not(feature = "postgres"),
                ignore = "needs a PostgreSQL server: ./scripts/test-server-postgres.sh"
            )]
            async fn $name() {
                let database = super::TestDatabase::postgres().await;
                super::$name(&database).await;
                database.remove().await;
            })*
        }
    };
}

pub const DOC: SignedDocumentId = SignedDocumentId([5; 16]);

/// テスト 1 つのためのデータベース
pub struct TestDatabase {
    pub url: String,
    cleanup: Cleanup,
}

enum Cleanup {
    Directory(TempDir),
    /// 管理用の接続先と、作ったデータベースの名前
    Database(String, String),
}

impl TestDatabase {
    pub async fn sqlite() -> Self {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("server.db");
        Self {
            url: format!("sqlite://{}", path.display().to_string().replace('\\', "/")),
            cleanup: Cleanup::Directory(dir),
        }
    }

    /// `FLEQUIT_TEST_POSTGRES_URL` のサーバに、テストごとのデータベースを作る
    pub async fn postgres() -> Self {
        let admin = std::env::var("FLEQUIT_TEST_POSTGRES_URL")
            .expect("set FLEQUIT_TEST_POSTGRES_URL to postgres://user:password@host/postgres");
        let name = format!("flequit_test_{}", Uuid::new_v4().simple());
        let db = Database::connect(&admin).await.unwrap();
        db.execute_unprepared(&format!("CREATE DATABASE {name}"))
            .await
            .unwrap();
        db.close().await.unwrap();
        let (server, _) = admin.rsplit_once('/').unwrap();
        Self {
            url: format!("{server}/{name}"),
            cleanup: Cleanup::Database(admin, name),
        }
    }

    pub async fn store(&self) -> Store {
        self.store_with(StorageKey::from_bytes(&[1; 32]))
            .await
            .unwrap()
    }

    pub async fn store_with(&self, key: StorageKey) -> Result<Store, StoreError> {
        Store::connect(&self.url, key).await
    }

    pub async fn remove(self) {
        match self.cleanup {
            Cleanup::Directory(dir) => drop(dir),
            Cleanup::Database(admin, name) => {
                let db = Database::connect(&admin).await.unwrap();
                db.execute_unprepared(&format!("DROP DATABASE {name} WITH (FORCE)"))
                    .await
                    .unwrap();
            }
        }
    }
}

/// ②と、その端末 1 台
pub struct Person {
    pub principal: Principal,
    pub recovery: SecretKey,
    pub device: SecretKey,
    pub entries: Vec<KeyEntry>,
}

impl Person {
    pub fn new() -> Self {
        Self::with_user(UserId::new())
    }

    pub fn with_user(user: UserId) -> Self {
        let recovery = SecretKey::generate();
        let device = SecretKey::generate();
        Self {
            principal: Principal {
                user,
                root: recovery.key_id(),
            },
            entries: vec![
                KeyEntry::root(user, &recovery),
                KeyEntry::add(user, KeyRole::Device, device.public_key(), &recovery),
            ],
            recovery,
            device,
        }
    }

    pub async fn registered(store: &Store) -> Self {
        let person = Self::new();
        store
            .add_key_entries(&person.principal, &person.entries)
            .await
            .unwrap();
        person
    }

    pub fn as_member(&self, role: MemberRole) -> AccessMember {
        AccessMember {
            principal: self.principal,
            role,
        }
    }

    /// `previous` に続く一覧を、この人の端末鍵で署名する
    pub fn access(
        &self,
        space: SpaceId,
        previous: Option<&AccessList>,
        owner: &Person,
        members: Vec<AccessMember>,
    ) -> AccessList {
        AccessList::sign(
            &self.device,
            previous,
            AccessListDraft {
                space,
                doc: DOC,
                owner: owner.principal,
                members,
                content: ContentMode::Readable,
                key_epoch: None,
            },
        )
        .unwrap()
    }
}

/// `owner` のプロジェクトの置き場と、最初のアクセスの一覧
pub async fn shared_space(
    store: &Store,
    owner: &Person,
    members: Vec<AccessMember>,
) -> (SpaceId, AccessList) {
    let space = store
        .create_space(
            &owner.principal,
            DOC,
            DocumentKind::Project,
            ContentMode::Readable,
        )
        .await
        .unwrap();
    let access = owner.access(space, None, owner, members);
    store
        .put_access(&owner.principal, &access, None)
        .await
        .unwrap();
    (space, access)
}

/// 1 つの鍵で、文書へ変更を書き続ける端末
pub struct Writer<'a> {
    key: &'a SecretKey,
    doc: AutoCommit,
    last: Option<SignatureRecord>,
    count: i64,
}

impl<'a> Writer<'a> {
    pub fn new(key: &'a SecretKey) -> Self {
        Self {
            key,
            doc: AutoCommit::new(),
            last: None,
            count: 0,
        }
    }

    /// 変更を 1 つ作り、その荷を返す
    pub fn write(&mut self, title: &str) -> Item {
        let before = self.doc.get_heads();
        self.count += 1;
        self.doc.put(ROOT, "title", title).unwrap();
        self.doc.put(ROOT, "count", self.count).unwrap();
        self.doc.commit();
        let (hashes, changes): (Vec<_>, Vec<_>) = self
            .doc
            .get_changes(&before)
            .iter()
            .map(|change| (change.hash().0, change.raw_bytes().to_vec()))
            .unzip();
        let record = SignatureRecord::sign(
            self.key,
            RecordKind::Changes,
            DOC,
            self.last.as_ref(),
            hashes,
        );
        self.last = Some(record.clone());
        Item::readable(record, &changes).unwrap()
    }
}

pub async fn push(store: &Store, person: &Person, space: SpaceId, item: &Item) -> PushOutcome {
    store
        .push_items(&person.principal, space, std::slice::from_ref(item))
        .await
        .unwrap()
        .remove(0)
}

/// 読めるすべての荷
pub async fn all_items(store: &Store, person: &Person, space: SpaceId) -> Vec<Item> {
    let page = store
        .items_after(&person.principal, space, 0, PageLimit::default())
        .await
        .unwrap();
    assert!(!page.has_more);
    let seqs: Vec<_> = page.items.iter().map(|item| item.seq).collect();
    assert_eq!(seqs, (1..=page.items.len() as u64).collect::<Vec<_>>());
    page.items.into_iter().map(|stored| stored.item).collect()
}
