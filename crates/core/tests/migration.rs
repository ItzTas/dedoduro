mod support;

use dedoduro_core::entity::{kinds, link_kinds, statuses};
use dedoduro_core::migration::{Migrator, check_extensions, migrate};
use dedoduro_core::model::Category;
use sea_orm::{ColumnTrait, ConnectionTrait, Database, EntityTrait, QueryFilter, QueryOrder};
use sea_orm_migration::MigratorTrait;

#[tokio::test]
async fn migrates_empty_database() {
    let Some(db) = support::database().await else {
        return;
    };

    Migrator::up(db.connection(), None).await.unwrap();

    check_extensions(db.connection()).await.unwrap();
    let tables = db
        .connection()
        .query_all_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT count(*) FROM information_schema.tables WHERE table_schema = 'public' AND table_name IN ('kinds', 'statuses', 'link_kinds', 'type_rules', 'secret_exceptions', 'records', 'record_versions', 'record_current', 'record_tags', 'record_refs', 'links', 'events', 'tokens', 'passkeys', 'passkey_codes', 'pending_actions', 'session_choices', 'uploads', 'blob_deletions', 'archive_files', 'archive_state')",
        ))
        .await
        .unwrap();
    assert_eq!(tables[0].try_get_by_index::<i64>(0).unwrap(), 21);
    let labels = db
        .connection()
        .query_one_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT enum_range(NULL::status_category)::text[]",
        ))
        .await
        .unwrap()
        .unwrap()
        .try_get_by_index::<Vec<String>>(0)
        .unwrap();
    assert_eq!(labels, ["open", "active", "done", "dropped"]);
}

#[tokio::test]
async fn migration_is_idempotent() {
    let Some(db) = support::database().await else {
        return;
    };

    Migrator::up(db.connection(), None).await.unwrap();
    Migrator::up(db.connection(), None).await.unwrap();

    assert_eq!(
        kinds::Entity::find()
            .all(db.connection())
            .await
            .unwrap()
            .len(),
        13
    );
}

#[tokio::test]
async fn seeds_builtin_kinds_statuses_and_link_kinds() {
    let Some(db) = support::database().await else {
        return;
    };
    Migrator::up(db.connection(), None).await.unwrap();

    let all_kinds = kinds::Entity::find().all(db.connection()).await.unwrap();
    assert_eq!(all_kinds.len(), 13);
    assert!(all_kinds.iter().all(|kind| kind.builtin));

    let error_statuses = statuses::Entity::find()
        .filter(statuses::Column::Kind.eq("error"))
        .order_by_asc(statuses::Column::Position)
        .all(db.connection())
        .await
        .unwrap();
    let pairs: Vec<(&str, Category)> = error_statuses
        .iter()
        .map(|status| (status.name.as_str(), status.category))
        .collect();
    assert_eq!(
        pairs,
        [
            ("open", Category::Open),
            ("solved", Category::Done),
            ("ignored", Category::Dropped)
        ]
    );

    let all_link_kinds = link_kinds::Entity::find()
        .all(db.connection())
        .await
        .unwrap();
    assert_eq!(all_link_kinds.len(), 10);
    let solves = link_kinds::Entity::find_by_id("solves")
        .one(db.connection())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(solves.from_kinds, Some(vec!["solution".to_owned()]));
    assert_eq!(solves.to_kinds, Some(vec!["error".to_owned()]));
}

#[tokio::test]
async fn missing_extension_is_named() {
    let Some(scratch) = support::scratch_database().await else {
        return;
    };
    let connection = Database::connect(scratch.url()).await.unwrap();
    connection
        .execute_unprepared(
            "CREATE EXTENSION pg_trgm; CREATE EXTENSION unaccent; CREATE EXTENSION vector;",
        )
        .await
        .unwrap();

    let error = migrate(&connection).await.unwrap_err();

    assert!(error.to_string().contains("pg_textsearch"), "{error}");
    assert!(!error.to_string().contains("pg_trgm"), "{error}");
}

#[tokio::test]
async fn bm25_portuguese_matches_without_accents() {
    let Some(db) = support::database().await else {
        return;
    };
    Migrator::up(db.connection(), None).await.unwrap();
    db.connection()
        .execute_unprepared(
            "INSERT INTO records (id, kind, created_at, author) VALUES
               ('0197d000-0000-7000-8000-000000000001', 'note', '2026-01-01T00:00:00Z', '{}'),
               ('0197d000-0000-7000-8000-000000000002', 'note', '2026-01-01T00:00:00Z', '{}');
             INSERT INTO record_current (record_id, kind, pinned, frozen, updated_at, search_text, trgm_text) VALUES
               ('0197d000-0000-7000-8000-000000000001', 'note', false, false, '2026-01-01T00:00:00Z', 'teste de integração', 'teste de integração'),
               ('0197d000-0000-7000-8000-000000000002', 'note', false, false, '2026-01-01T00:00:00Z', 'receita de bolo', 'receita de bolo');",
        )
        .await
        .unwrap();

    let rows = db
        .connection()
        .query_all_raw(sea_orm::Statement::from_string(
            sea_orm::DbBackend::Postgres,
            "SELECT record_id::text, search_text <@> to_bm25query('testes de integracao', 'record_current_bm25_pt') AS score FROM record_current ORDER BY score LIMIT 1",
        ))
        .await
        .unwrap();

    assert_eq!(
        rows[0].try_get_by_index::<String>(0).unwrap(),
        "0197d000-0000-7000-8000-000000000001"
    );
    assert!(rows[0].try_get_by_index::<f64>(1).unwrap() < 0.0);
}
