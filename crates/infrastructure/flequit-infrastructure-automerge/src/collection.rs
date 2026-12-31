//! エンティティの集合（[`Collection`]）を、開いている文書で読み書きする
//!
//! 集合の形は [`flequit_automerge::collection`] を参照。

use automerge::transaction::Transaction;
use flequit_automerge::ContentError;
use flequit_automerge::collection::{
    Collection, delete_entries, delete_entries_where, put_entries, read_collection, read_entry,
    replace_entries, to_entries,
};
use serde::Serialize;
use serde::de::DeserializeOwned;

use super::document::Document;
use crate::errors::automerge_error::AutomergeError;

#[cfg(test)]
mod tests;

impl Document {
    /// 集合の全エンティティを返す。集合が無ければ空
    pub async fn load_collection<T: DeserializeOwned>(
        &self,
        collection: &Collection<T>,
    ) -> Result<Vec<T>, AutomergeError> {
        Ok(self
            .handle
            .with_doc(|doc| read_collection(doc, collection))?)
    }

    /// `key` のエンティティを返す
    pub async fn load_entry<T: DeserializeOwned>(
        &self,
        collection: &Collection<T>,
        key: &str,
    ) -> Result<Option<T>, AutomergeError> {
        Ok(self
            .handle
            .with_doc(|doc| read_entry(doc, collection, key))?)
    }

    /// エンティティを追加する。既にあれば、変わったフィールドだけを書き換える
    pub async fn put_entry<T: Serialize + DeserializeOwned>(
        &self,
        collection: &Collection<T>,
        entity: &T,
    ) -> Result<(), AutomergeError> {
        self.put_entries(collection, std::slice::from_ref(entity))
            .await
    }

    /// [`Self::put_entry`] を 1 つの変更としてまとめて行う
    pub async fn put_entries<T: Serialize + DeserializeOwned>(
        &self,
        collection: &Collection<T>,
        entities: &[T],
    ) -> Result<(), AutomergeError> {
        let entries = to_entries(collection, entities)?;
        self.transact(|tx| put_entries(tx, collection, &entries))
    }

    /// `key` のエンティティを消す。あったかどうかを返す
    pub async fn delete_entry<T: DeserializeOwned>(
        &self,
        collection: &Collection<T>,
        key: &str,
    ) -> Result<bool, AutomergeError> {
        let deleted = self.delete_entries(collection, &[key.to_string()]).await?;
        Ok(deleted > 0)
    }

    /// `keys` のエンティティを 1 つの変更として消す。消した件数を返す
    pub async fn delete_entries<T: DeserializeOwned>(
        &self,
        collection: &Collection<T>,
        keys: &[String],
    ) -> Result<usize, AutomergeError> {
        self.transact(|tx| delete_entries(tx, collection, keys))
    }

    /// `remove` が真を返すエンティティを 1 つの変更として消す。消した件数を返す
    pub async fn delete_entries_where<T: DeserializeOwned>(
        &self,
        collection: &Collection<T>,
        remove: impl Fn(&T) -> bool,
    ) -> Result<usize, AutomergeError> {
        self.transact(|tx| delete_entries_where(tx, collection, remove))
    }

    /// 集合を `entities` にする。変わったエンティティは差分だけを書き、無いものは消す
    ///
    /// 集合全体を読んでから書く処理に使うと、その間に追加されたエンティティまで消える。
    /// 個々の追加・更新・削除には [`Self::put_entry`] や [`Self::delete_entry`] を使うこと。
    pub async fn replace_collection<T: Serialize + DeserializeOwned>(
        &self,
        collection: &Collection<T>,
        entities: &[T],
    ) -> Result<(), AutomergeError> {
        let entries = to_entries(collection, entities)?;
        self.transact(|tx| replace_entries(tx, collection, &entries))
    }

    /// `write` を 1 つのトランザクションで行う。エラーならロールバックする
    fn transact<R>(
        &self,
        write: impl FnOnce(&mut Transaction) -> Result<R, ContentError>,
    ) -> Result<R, AutomergeError> {
        self.handle.with_doc_mut(|doc| {
            let mut tx = doc.transaction();
            let result = write(&mut tx)?;
            tx.commit();
            Ok(result)
        })
    }
}
