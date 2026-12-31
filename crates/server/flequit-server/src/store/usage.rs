//! 1 人が預けている量
//!
//! 置き場ごとに、今の方式の荷（記録と本体）の大きさを数えておく。どの置き場も、1 人の分にだけ数える。

use std::collections::HashMap;

use flequit_sync::{Principal, SpaceId};
use sea_orm::sea_query::Expr;
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter, QuerySelect};
use uuid::Uuid;

use super::entities::{login_account, space};
use super::{Store, StoreError, from_db};

/// PostgreSQL では `SUM` が別の型になるので、揃える
const TOTAL: &str = "CAST(SUM(stored_bytes) AS BIGINT)";

impl Store {
    /// アカウントの人が預けているバイト数。②がまだ無ければ 0
    pub async fn stored_bytes(&self, account: Uuid) -> Result<u64, StoreError> {
        let row = login_account::Entity::find_by_id(account)
            .one(&self.db)
            .await?
            .ok_or(StoreError::BadCredentials)?;
        match (row.user_id, &row.root) {
            (Some(user), Some(root)) => from_db(total(&self.db, user, root).await?),
            _ => Ok(0),
        }
    }

    /// 人ごとの、預けているバイト数
    pub(super) async fn stored_bytes_of_all(
        &self,
    ) -> Result<HashMap<(Uuid, Vec<u8>), u64>, StoreError> {
        space::Entity::find()
            .select_only()
            .column(space::Column::PayerUserId)
            .column(space::Column::PayerRoot)
            .column_as(Expr::cust(TOTAL), "total")
            .filter(space::Column::PayerUserId.is_not_null())
            .filter(space::Column::PayerRoot.is_not_null())
            .group_by(space::Column::PayerUserId)
            .group_by(space::Column::PayerRoot)
            .into_tuple::<(Uuid, Vec<u8>, i64)>()
            .all(&self.db)
            .await?
            .into_iter()
            .map(|(user, root, total)| Ok(((user, root), from_db(total)?)))
            .collect()
    }
}

async fn total(db: &impl ConnectionTrait, user: Uuid, root: &[u8]) -> Result<i64, StoreError> {
    let total: Option<Option<i64>> = space::Entity::find()
        .select_only()
        .column_as(Expr::cust(TOTAL), "total")
        .filter(space::Column::PayerUserId.eq(user))
        .filter(space::Column::PayerRoot.eq(root))
        .into_tuple()
        .one(db)
        .await?;
    Ok(total.flatten().unwrap_or(0))
}

/// 置き場 `row` の分を数える人が、あと何バイト預けられるか。`row` をロックしてから呼ぶ
///
/// 同じ人の別の置き場へ同時に書かれた分は見えない。その間だけ、要求 1 つの大きさまで超えることがある。
pub(super) async fn room_for(
    txn: &impl ConnectionTrait,
    row: &space::Model,
    limit: u64,
) -> Result<Option<i64>, StoreError> {
    let (Some(user), Some(root)) = (row.payer_user_id, &row.payer_root) else {
        return Ok(None);
    };
    let used = total(txn, user, root).await?;
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    Ok(Some(limit.saturating_sub(used).max(0)))
}

/// 置き場を `person` の分に数える
///
/// 所有者として自分で一覧に署名したときに呼ぶ。引き継がせただけでは移さない。移すと、他人の分を勝手に
/// 使い切ることも、居ない人に引き継がせて上限を逃れることもできてしまう。
pub(super) async fn charge_to(
    txn: &impl ConnectionTrait,
    space: SpaceId,
    person: &Principal,
) -> Result<(), StoreError> {
    space::Entity::update_many()
        .col_expr(space::Column::PayerUserId, person.user.0.into())
        .col_expr(space::Column::PayerRoot, person.root.0.to_vec().into())
        .filter(space::Column::Id.eq(space.0))
        .exec(txn)
        .await?;
    Ok(())
}
