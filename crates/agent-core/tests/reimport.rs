use agent_core::{data_mgmt as dm, store::Store};
use anyhow::Result;
use tempfile::tempdir;

fn seed(store: &Store) -> Result<()> {
    store.connect()?.execute_batch(
        "INSERT INTO deleted_tombstones VALUES
         ('deepseek','s','a',1,'user_deleted',''),
         ('deepseek','s','b',1,'v9_ambiguous_empty_scope',''),
         ('codex','s','a',1,'user_deleted','');
         INSERT INTO cursors VALUES ('dsh','s','v',3), ('codex','s','v',4);
         INSERT INTO dsh_repair_sessions VALUES ('s','pending',1);",
    )?;
    Ok(())
}

#[test]
fn reimport_rejects_unverified_wrong_provider_and_replaced_markers() -> Result<()> {
    let dir = tempdir()?;
    let store = Store::open(&dir.path().join("monitor.sqlite"))?;
    seed(&store)?;
    let version = store.usage_data_version()?;
    let preview = dm::preview_reimport_deleted(&store, "deepseek")?;
    assert_eq!(preview.tombstoned_rows, 2);
    assert_eq!(preview.user_deleted_tombstones, 1);
    assert_eq!(preview.ambiguous_tombstones, 1);
    let token = &preview.preview_token;
    assert!(dm::allow_reimport_deleted(&store, "deepseek", "").is_err());
    assert!(dm::allow_reimport_deleted(&store, "codex", token).is_err());
    let db = store.connect()?;
    db.execute(
        "UPDATE deleted_tombstones SET response='c' WHERE response='b'",
        [],
    )?;
    assert!(dm::allow_reimport_deleted(&store, "deepseek", token).is_err());
    assert_eq!(store.usage_data_version()?, version);
    for (table, n) in [
        ("cursors", 2),
        ("deleted_tombstones", 3),
        ("dsh_repair_sessions", 1),
    ] {
        let count: i64 =
            db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))?;
        assert_eq!(count, n);
    }
    let fresh = dm::preview_reimport_deleted(&store, "deepseek")?;
    assert_eq!(
        dm::allow_reimport_deleted(&store, "deepseek", &fresh.preview_token)?,
        (2, 1)
    );
    assert!(dm::allow_reimport_deleted(&store, "deepseek", &fresh.preview_token).is_err());
    assert_eq!(
        dm::preview_reimport_deleted(&store, "codex")?.tombstoned_rows,
        1
    );
    Ok(())
}

#[test]
fn reimport_rejects_zero_and_stale_preview_after_identical_restore() -> Result<()> {
    let dir = tempdir()?;
    let store = Store::open(&dir.path().join("monitor.sqlite"))?;
    store
        .connect()?
        .execute("INSERT INTO cursors VALUES ('dsh','keep','a',1)", [])?;
    let empty = dm::preview_reimport_deleted(&store, "deepseek")?;
    assert_eq!(empty.tombstoned_rows, 0);
    assert!(dm::allow_reimport_deleted(&store, "deepseek", &empty.preview_token).is_err());
    seed(&store)?;
    let preview = dm::preview_reimport_deleted(&store, "deepseek")?;
    let backup = dm::create_database_backup(&store, &dir.path().join("backup"))?;
    dm::restore_database_backup(
        &store,
        std::path::Path::new(&backup.path),
        &dir.path().join("safety"),
    )?;
    assert!(dm::allow_reimport_deleted(&store, "deepseek", &preview.preview_token).is_err());
    let fresh = dm::preview_reimport_deleted(&store, "deepseek")?;
    assert_eq!(
        dm::allow_reimport_deleted(&store, "deepseek", &fresh.preview_token)?,
        (2, 2)
    );
    Ok(())
}
