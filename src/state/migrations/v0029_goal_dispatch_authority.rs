//! Fence old writers before introducing the tagged immutable reservation payload.
use super::Migration;
use crate::{GraphPhase, StateError, graph_repository as graph};
use rusqlite::Connection;

pub(crate) const MIGRATION: Migration = Migration {
    version: 29,
    name: "goal_dispatch_authority",
    sql: "INSERT INTO state_schema_version(version,migration_name) VALUES (29,'goal_dispatch_authority');",
};

pub(crate) fn apply(conn: &Connection) -> Result<(), StateError> {
    graph::migrate_step(conn, |conn| {
        graph::verify_v28(conn, GraphPhase::Migration)?;
        conn.execute_batch(MIGRATION.sql)
            .map_err(|error| graph::sqlite_error(GraphPhase::Migration, error))?;
        graph::verify_current(conn, GraphPhase::Migration)
    })
}
