//! Centralized MySQL row-level locking helpers for tournament settings.
//!
//! Serializing tournament state transitions through `tab_tabsettings` rows
//! (`cur_round`, `tot_rounds`, `pairing_released`) prevents concurrent pairing,
//! ballot, check-in, restore, and board actions from interleaving inconsistently.

use sqlx::MySqlConnection;

use crate::domain::setting_key;

/// Locks the `cur_round` setting row for update, failing if not initialized.
pub async fn lock_round(db: &mut MySqlConnection) -> Result<i32, sqlx::Error> {
    lock_round_if_configured(db)
        .await?
        .ok_or(sqlx::Error::RowNotFound)
}

/// Locks the `cur_round` setting row for update when present.
pub async fn lock_round_if_configured(
    db: &mut MySqlConnection,
) -> Result<Option<i32>, sqlx::Error> {
    lock_setting(db, setting_key::CUR_ROUND).await
}

/// Locks a single `tab_tabsettings` row by key (`ORDER BY id LIMIT 1 FOR UPDATE`).
pub async fn lock_setting(db: &mut MySqlConnection, key: &str) -> Result<Option<i32>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT id FROM tab_tabsettings WHERE `key` = ? ORDER BY id LIMIT 1 FOR UPDATE",
    )
    .bind(key)
    .fetch_optional(db)
    .await
}

/// Locks both `tot_rounds` and `cur_round` rows in primary-key order (`ORDER BY id`).
pub async fn lock_tournament_gate(db: &mut MySqlConnection) -> Result<(), sqlx::Error> {
    sqlx::query(
        "SELECT id FROM tab_tabsettings WHERE `key` IN ('tot_rounds','cur_round') ORDER BY id FOR UPDATE",
    )
    .fetch_all(db)
    .await?;
    Ok(())
}
