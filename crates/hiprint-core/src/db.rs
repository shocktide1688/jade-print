//! Print log store.
//!
//! Schema and query semantics mirror `tools/database.js`, `tools/utils.js`
//! (`queryPrintStatus`) and `src/printLog.js` (`fetchPrintLogs`) from the
//! Electron client, so an existing `database.sqlite` opens as-is and the
//! `getPrintStatus` / `print-logs` payloads keep their exact shape.
//!
//! Two deliberate differences, both of which only affect cases where the old
//! behaviour was wrong or unsafe:
//!
//! * `ORDER BY` / `LIMIT` / `OFFSET` are whitelisted and bound as parameters.
//!   The Electron client concatenated all three straight from the renderer.
//! * Timestamps are converted from UTC to `+08:00` properly. The old code did
//!   `dayjs(ts).add(8, "hour")`, which parses the timezone-less UTC string as
//!   *local* time first — correct by accident on a UTC+8 machine, wrong
//!   everywhere else.

use chrono::{NaiveDateTime, TimeDelta};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use thiserror::Error;

/// SQLite's bound-parameter ceiling, which `getPrintStatus` relies on.
pub const SQLITE_MAX_VARIABLE_NUMBER: usize = 999;

/// Schema version written to `PRAGMA user_version`.
const SCHEMA_VERSION: i64 = 1;

/// Columns returned by `getPrintStatus` and the print-log list. Deliberately
/// excludes `data`, which holds the whole print payload and can be megabytes.
const LIST_COLUMNS: &str = "id, timestamp, socketId, clientType, printer, templateId, pageNum, status, rePrintAble, errorMessage";

#[derive(Debug, Error)]
pub enum DbError {
    #[error("cannot open database at {path}: {source}")]
    Open {
        path: PathBuf,
        #[source]
        source: rusqlite::Error,
    },
    #[error("database query failed: {0}")]
    Query(#[from] rusqlite::Error),
    #[error("cannot copy legacy database {from} to {to}: {source}")]
    Copy {
        from: PathBuf,
        to: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid log query: {0}")]
    InvalidQuery(String),
    #[error("templateIds 长度超过限制，最多支持 {SQLITE_MAX_VARIABLE_NUMBER} 个 / templateIds exceeds limit, max {SQLITE_MAX_VARIABLE_NUMBER}")]
    TooManyTemplateIds,
    #[error("cannot serialise log row: {0}")]
    Serialise(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, DbError>;

/// A row as it appears on the wire, for both `printStatus` and `print-logs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogRow {
    pub id: i64,
    pub timestamp: String,
    #[serde(rename = "socketId")]
    pub socket_id: Option<String>,
    #[serde(rename = "clientType")]
    pub client_type: Option<String>,
    pub printer: Option<String>,
    #[serde(rename = "templateId")]
    pub template_id: Option<String>,
    #[serde(rename = "pageNum")]
    pub page_num: Option<i64>,
    pub status: Option<String>,
    #[serde(rename = "rePrintAble")]
    pub re_print_able: Option<i64>,
    #[serde(rename = "errorMessage")]
    pub error_message: Option<String>,
}

/// A full row, including the `data` column needed to reprint a job.
#[derive(Debug, Clone, PartialEq)]
pub struct FullRow {
    pub row: LogRow,
    /// `JSON.stringify(payload)` as stored. `None` when the column is NULL.
    pub data: Option<String>,
}

/// A new print-log entry.
#[derive(Debug, Clone, Default)]
pub struct NewLogEntry {
    pub socket_id: Option<String>,
    pub client_type: Option<String>,
    pub printer: Option<String>,
    pub template_id: Option<String>,
    /// The whole print payload, serialised.
    pub data: Option<String>,
    pub page_num: Option<i64>,
    /// `"success"` or `"failed"`.
    pub status: Option<String>,
    pub re_print_able: Option<i64>,
    pub error_message: Option<String>,
}

/// Typed replacement for the SQL fragments the print-log window used to build
/// in the renderer and hand to the main process for string concatenation.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LogFilter {
    pub from: Option<String>,
    pub to: Option<String>,
    pub client_type: Option<String>,
    pub status: Option<String>,
}

/// Columns the print-log window is allowed to sort by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortColumn {
    Timestamp,
    ClientType,
    Status,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogSort {
    pub column: SortColumn,
    pub descending: bool,
}

impl Default for LogSort {
    fn default() -> Self {
        LogSort {
            column: SortColumn::Timestamp,
            descending: true,
        }
    }
}

impl SortColumn {
    fn as_sql(self) -> &'static str {
        match self {
            SortColumn::Timestamp => "timestamp",
            SortColumn::ClientType => "clientType",
            SortColumn::Status => "status",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LogPage {
    pub current_page: u32,
    pub page_size: u32,
}

impl Default for LogPage {
    fn default() -> Self {
        LogPage {
            current_page: 1,
            page_size: 20,
        }
    }
}

impl LogPage {
    fn offset(&self) -> i64 {
        i64::from(self.current_page.saturating_sub(1)) * i64::from(self.page_size)
    }
}

pub struct PrintLogStore {
    conn: Mutex<Connection>,
    path: PathBuf,
}

impl PrintLogStore {
    /// Open (creating if needed) and bring the schema up to date.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|source| DbError::Copy {
                    from: path.to_path_buf(),
                    to: path.to_path_buf(),
                    source,
                })?;
            }
        }
        let conn = Connection::open(path).map_err(|source| DbError::Open {
            path: path.to_path_buf(),
            source,
        })?;
        let store = PrintLogStore {
            conn: Mutex::new(conn),
            path: path.to_path_buf(),
        };
        store.ensure_schema()?;
        Ok(store)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn ensure_schema(&self) -> Result<()> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS print_logs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp DATETIME DEFAULT CURRENT_TIMESTAMP,
                socketId TEXT,
                clientType TEXT,
                printer TEXT,
                templateId TEXT,
                data TEXT,
                pageNum INTEGER,
                status TEXT,
                errorMessage TEXT
            );",
        )?;

        // The Electron client added `rePrintAble` with an unconditional ALTER
        // that it tolerated failing on every start. Checking the column list is
        // equivalent and quieter.
        let has_re_print_able = {
            let mut stmt = conn.prepare("PRAGMA table_info(print_logs)")?;
            let columns: Vec<String> = stmt
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<std::result::Result<_, _>>()?;
            columns.iter().any(|c| c == "rePrintAble")
        };
        if !has_re_print_able {
            conn.execute(
                "ALTER TABLE print_logs ADD COLUMN rePrintAble INTEGER DEFAULT 1",
                [],
            )?;
        }

        conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        Ok(())
    }

    pub fn insert(&self, entry: &NewLogEntry) -> Result<i64> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        conn.execute(
            "INSERT INTO print_logs
                (socketId, clientType, printer, templateId, data, pageNum, status, rePrintAble, errorMessage)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                entry.socket_id,
                entry.client_type,
                entry.printer,
                entry.template_id,
                entry.data,
                entry.page_num,
                entry.status,
                entry.re_print_able,
                entry.error_message,
            ],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// `getPrintStatus`: the most recent 20 rows when `template_ids` is empty,
    /// otherwise every row matching one of the ids.
    pub fn query_status(&self, template_ids: &[String]) -> Result<Vec<LogRow>> {
        if template_ids.is_empty() {
            let sql = format!(
                "SELECT {LIST_COLUMNS} FROM print_logs ORDER BY timestamp DESC, id DESC LIMIT 20"
            );
            return self.query_rows(&sql, params![]);
        }
        if template_ids.len() > SQLITE_MAX_VARIABLE_NUMBER {
            return Err(DbError::TooManyTemplateIds);
        }
        let placeholders = vec!["?"; template_ids.len()].join(",");
        let sql = format!(
            "SELECT {LIST_COLUMNS} FROM print_logs \
             WHERE templateId IN ({placeholders}) \
             ORDER BY timestamp DESC, id DESC"
        );
        self.query_rows(&sql, rusqlite::params_from_iter(template_ids.iter()))
    }

    /// The print-log window's list query. Returns the page plus the total row
    /// count for the same filter.
    pub fn query_logs(
        &self,
        filter: &LogFilter,
        sort: LogSort,
        page: LogPage,
    ) -> Result<(Vec<LogRow>, i64)> {
        if page.page_size == 0 || page.page_size > 1000 {
            return Err(DbError::InvalidQuery(format!(
                "pageSize must be between 1 and 1000, got {}",
                page.page_size
            )));
        }
        if page.current_page == 0 {
            return Err(DbError::InvalidQuery("currentPage must be at least 1".into()));
        }

        let mut clauses: Vec<&'static str> = Vec::new();
        // Every filter value is a string, so binding is a plain Vec<String>.
        let mut binds: Vec<String> = Vec::new();
        if let Some(v) = &filter.from {
            clauses.push("timestamp >= ?");
            binds.push(v.clone());
        }
        if let Some(v) = &filter.to {
            clauses.push("timestamp <= ?");
            binds.push(v.clone());
        }
        if let Some(v) = &filter.client_type {
            clauses.push("clientType = ?");
            binds.push(v.clone());
        }
        if let Some(v) = &filter.status {
            clauses.push("status = ?");
            binds.push(v.clone());
        }

        let where_sql = if clauses.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", clauses.join(" AND "))
        };
        let direction = if sort.descending { "DESC" } else { "ASC" };
        let list_sql = format!(
            "SELECT {LIST_COLUMNS} FROM print_logs{where_sql} \
             ORDER BY {} {direction} LIMIT ? OFFSET ?",
            sort.column.as_sql()
        );
        let count_sql = format!("SELECT COUNT(*) FROM print_logs{where_sql}");

        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());

        let mut list_binds: Vec<String> = binds.clone();
        list_binds.push(page.page_size.to_string());
        list_binds.push(page.offset().to_string());

        let mut stmt = conn.prepare(&list_sql)?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(list_binds.iter()), row_from_sql)?
            .collect::<std::result::Result<Vec<_>, _>>()?;

        let total: i64 = conn.query_row(
            &count_sql,
            rusqlite::params_from_iter(binds.iter()),
            |row| row.get(0),
        )?;

        Ok((rows, total))
    }

    /// Fetch a whole row, including `data`, for reprinting.
    pub fn get_for_reprint(&self, id: i64) -> Result<Option<FullRow>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let sql = format!("SELECT {LIST_COLUMNS}, data FROM print_logs WHERE id = ?1");
        conn.query_row(&sql, params![id], |row| {
            Ok(FullRow {
                row: row_from_sql(row)?,
                data: row.get(10)?,
            })
        })
        .optional()
        .map_err(DbError::from)
    }

    pub fn clear(&self) -> Result<usize> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        Ok(conn.execute("DELETE FROM print_logs", [])?)
    }

    fn query_rows<P: rusqlite::Params>(&self, sql: &str, params: P) -> Result<Vec<LogRow>> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt
            .query_map(params, row_from_sql)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }
}

fn row_from_sql(row: &rusqlite::Row<'_>) -> rusqlite::Result<LogRow> {
    Ok(LogRow {
        id: row.get(0)?,
        timestamp: row.get(1)?,
        socket_id: row.get(2)?,
        client_type: row.get(3)?,
        printer: row.get(4)?,
        template_id: row.get(5)?,
        page_num: row.get(6)?,
        status: row.get(7)?,
        re_print_able: row.get(8)?,
        error_message: row.get(9)?,
    })
}

/// Turn the `condition` fragments and `params` the print-log window sends into
/// a typed filter, rejecting anything that is not one of the four known shapes.
///
/// The renderer builds these fragments itself, so accepting them verbatim (as
/// the Electron client did) would let a compromised renderer inject SQL.
pub fn filter_from_conditions(conditions: &[String], params: &[Json]) -> Result<LogFilter> {
    if conditions.len() != params.len() {
        return Err(DbError::InvalidQuery(format!(
            "condition/params length mismatch: {} vs {}",
            conditions.len(),
            params.len()
        )));
    }
    let mut filter = LogFilter::default();
    for (condition, param) in conditions.iter().zip(params.iter()) {
        let text = match param {
            Json::String(s) => s.clone(),
            Json::Number(n) => n.to_string(),
            other => {
                return Err(DbError::InvalidQuery(format!(
                    "unsupported parameter type for {condition:?}: {other}"
                )))
            }
        };
        match condition.trim() {
            "timestamp >= ?" => filter.from = Some(text),
            "timestamp <= ?" => filter.to = Some(text),
            "clientType = ?" => filter.client_type = Some(text),
            "status = ?" => filter.status = Some(text),
            other => {
                return Err(DbError::InvalidQuery(format!(
                    "unsupported condition: {other:?}"
                )))
            }
        }
    }
    Ok(filter)
}

/// Whitelist the sort the print-log window asks for.
pub fn sort_from_request(prop: Option<&str>, order: Option<&str>) -> Result<Option<LogSort>> {
    let (Some(prop), Some(order)) = (prop, order) else {
        return Ok(None);
    };
    let column = match prop {
        "timestamp" => SortColumn::Timestamp,
        "clientType" => SortColumn::ClientType,
        "status" => SortColumn::Status,
        other => {
            return Err(DbError::InvalidQuery(format!(
                "unsupported sort column: {other:?}"
            )))
        }
    };
    // Element UI sends "ascending" / "descending".
    let descending = match order {
        "descending" | "desc" | "DESC" => true,
        "ascending" | "asc" | "ASC" => false,
        other => {
            return Err(DbError::InvalidQuery(format!(
                "unsupported sort order: {other:?}"
            )))
        }
    };
    Ok(Some(LogSort {
        column,
        descending,
    }))
}

/// Convert a stored UTC timestamp to the `+08:00` rendering the print-log
/// window shows.
///
/// Stored values come from SQLite's `CURRENT_TIMESTAMP`, i.e. `YYYY-MM-DD
/// HH:MM:SS` in UTC with no zone marker.
pub fn format_timestamp_for_display(stored: &str) -> String {
    let Ok(naive) = NaiveDateTime::parse_from_str(stored, "%Y-%m-%d %H:%M:%S") else {
        // Unexpected shape: hand it back untouched rather than corrupting it.
        return stored.to_string();
    };
    (naive + TimeDelta::hours(8)).format("%Y-%m-%d %H:%M:%S").to_string()
}

/// Locate and adopt an existing Electron-client database.
///
/// Returns the path that was adopted, if any. Nothing is copied when `dest`
/// already exists, so a second launch never overwrites the live database.
pub fn adopt_legacy_database(candidates: &[PathBuf], dest: &Path) -> Result<Option<PathBuf>> {
    if dest.exists() {
        return Ok(None);
    }
    let Some(found) = candidates.iter().find(|p| p.exists()) else {
        return Ok(None);
    };
    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|source| DbError::Copy {
                from: found.clone(),
                to: dest.to_path_buf(),
                source,
            })?;
        }
    }
    std::fs::copy(found, dest).map_err(|source| DbError::Copy {
        from: found.clone(),
        to: dest.to_path_buf(),
        source,
    })?;
    tracing::info!(from = %found.display(), to = %dest.display(), "adopted legacy print log database");
    Ok(Some(found.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_db(name: &str) -> (PathBuf, PrintLogStore) {
        let dir = std::env::temp_dir().join(format!("hiprint-db-{name}-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("database.sqlite");
        let store = PrintLogStore::open(&path).unwrap();
        (path, store)
    }

    fn entry(template: &str, status: &str) -> NewLogEntry {
        NewLogEntry {
            socket_id: Some("sock-1".into()),
            client_type: Some("local".into()),
            printer: Some("XP-58".into()),
            template_id: Some(template.into()),
            data: Some(r#"{"html":"<div>中文</div>"}"#.into()),
            page_num: Some(2),
            status: Some(status.into()),
            re_print_able: Some(1),
            error_message: None,
        }
    }

    #[test]
    fn creates_the_electron_schema() {
        let (path, store) = temp_db("schema");
        let conn = store.conn.lock().unwrap();
        let mut stmt = conn.prepare("PRAGMA table_info(print_logs)").unwrap();
        let columns: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(1))
            .unwrap()
            .map(|c| c.unwrap())
            .collect();
        for expected in [
            "id",
            "timestamp",
            "socketId",
            "clientType",
            "printer",
            "templateId",
            "data",
            "pageNum",
            "status",
            "errorMessage",
            "rePrintAble",
        ] {
            assert!(columns.iter().any(|c| c == expected), "missing {expected}");
        }
        drop(stmt);
        drop(conn);
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn adopts_a_legacy_database_without_reprintable() {
        let dir = std::env::temp_dir().join(format!("hiprint-legacy-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let legacy = dir.join("legacy.sqlite");

        // Build a pre-rePrintAble database exactly as old versions created it.
        {
            let conn = Connection::open(&legacy).unwrap();
            conn.execute_batch(
                "CREATE TABLE print_logs (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    timestamp DATETIME DEFAULT CURRENT_TIMESTAMP,
                    socketId TEXT, clientType TEXT, printer TEXT, templateId TEXT,
                    data TEXT, pageNum INTEGER, status TEXT, errorMessage TEXT
                );
                INSERT INTO print_logs (socketId, clientType, printer, templateId, data, pageNum, status)
                VALUES ('s1','local','XP-58','tpl-old','{\"html\":\"x\"}',1,'success');",
            )
            .unwrap();
        }

        let dest = dir.join("new/database.sqlite");
        let adopted = adopt_legacy_database(std::slice::from_ref(&legacy), &dest).unwrap();
        assert_eq!(adopted.as_deref(), Some(legacy.as_path()));

        let store = PrintLogStore::open(&dest).unwrap();
        let rows = store.query_status(&[]).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].template_id.as_deref(), Some("tpl-old"));
        // The migration must have added the column and backfilled its default.
        assert_eq!(rows[0].re_print_able, Some(1));

        // A second launch must not re-copy over the live database.
        store.insert(&entry("tpl-new", "success")).unwrap();
        let again = adopt_legacy_database(std::slice::from_ref(&legacy), &dest).unwrap();
        assert!(again.is_none());
        assert_eq!(store.query_status(&[]).unwrap().len(), 2);

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn adopt_returns_none_when_no_candidate_exists() {
        let dir = std::env::temp_dir().join(format!("hiprint-none-{}", uuid::Uuid::now_v7()));
        let dest = dir.join("database.sqlite");
        let adopted =
            adopt_legacy_database(&[dir.join("missing.sqlite")], &dest).unwrap();
        assert!(adopted.is_none());
        assert!(!dest.exists());
    }

    #[test]
    fn status_query_orders_newest_first_and_caps_at_twenty() {
        let (path, store) = temp_db("status");
        for i in 0..25 {
            store.insert(&entry(&format!("tpl-{i}"), "success")).unwrap();
        }
        let rows = store.query_status(&[]).unwrap();
        assert_eq!(rows.len(), 20, "empty templateIds must cap at 20");
        // Newest first: the last inserted id leads.
        assert_eq!(rows[0].template_id.as_deref(), Some("tpl-24"));
        assert_eq!(rows[0].id, 25);
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn status_query_filters_by_template_ids_without_a_limit() {
        let (path, store) = temp_db("filter");
        for i in 0..30 {
            store.insert(&entry(&format!("tpl-{i}"), "success")).unwrap();
        }
        let rows = store
            .query_status(&["tpl-3".to_string(), "tpl-17".to_string()])
            .unwrap();
        assert_eq!(rows.len(), 2);
        let ids: Vec<&str> = rows
            .iter()
            .filter_map(|r| r.template_id.as_deref())
            .collect();
        assert!(ids.contains(&"tpl-3") && ids.contains(&"tpl-17"));
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn status_query_rejects_more_than_999_ids() {
        let (path, store) = temp_db("limit");
        let ids: Vec<String> = (0..1000).map(|i| format!("t{i}")).collect();
        let err = store.query_status(&ids).unwrap_err();
        assert!(matches!(err, DbError::TooManyTemplateIds));
        // The message is part of the wire contract (printStatusError.msg).
        let text = err.to_string();
        assert!(text.contains("999"), "{text}");
        assert!(text.contains("templateIds 长度超过限制"), "{text}");

        let ok: Vec<String> = (0..999).map(|i| format!("t{i}")).collect();
        assert!(store.query_status(&ok).is_ok());
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn status_rows_serialise_with_the_wire_key_names() {
        let (path, store) = temp_db("wire");
        store.insert(&entry("tpl-1", "failed")).unwrap();
        let rows = store.query_status(&[]).unwrap();
        let json = serde_json::to_value(&rows[0]).unwrap();
        for key in [
            "id",
            "timestamp",
            "socketId",
            "clientType",
            "printer",
            "templateId",
            "pageNum",
            "status",
            "rePrintAble",
            "errorMessage",
        ] {
            assert!(json.get(key).is_some(), "missing {key}");
        }
        // `data` must never reach the plugin side.
        assert!(json.get("data").is_none());
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn null_socket_id_survives_for_reprinted_jobs() {
        let (path, store) = temp_db("null");
        store
            .insert(&NewLogEntry {
                socket_id: None,
                client_type: Some("local".into()),
                template_id: Some("t".into()),
                status: Some("success".into()),
                ..NewLogEntry::default()
            })
            .unwrap();
        let rows = store.query_status(&[]).unwrap();
        assert_eq!(rows[0].socket_id, None);
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn log_query_paginates_and_reports_the_total() {
        let (path, store) = temp_db("page");
        for i in 0..25 {
            store.insert(&entry(&format!("tpl-{i}"), "success")).unwrap();
        }
        let (rows, total) = store
            .query_logs(
                &LogFilter::default(),
                LogSort {
                    column: SortColumn::Timestamp,
                    descending: false,
                },
                LogPage {
                    current_page: 2,
                    page_size: 10,
                },
            )
            .unwrap();
        assert_eq!(total, 25);
        assert_eq!(rows.len(), 10);
        // Ascending by timestamp, oldest first; page 2 starts at row 11.
        assert_eq!(rows[0].template_id.as_deref(), Some("tpl-10"));

        let (last, _) = store
            .query_logs(
                &LogFilter::default(),
                LogSort::default(),
                LogPage {
                    current_page: 3,
                    page_size: 10,
                },
            )
            .unwrap();
        assert_eq!(last.len(), 5);
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn log_query_applies_every_filter() {
        let (path, store) = temp_db("filters");
        store.insert(&entry("a", "success")).unwrap();
        store.insert(&entry("b", "failed")).unwrap();
        let mut transit = entry("c", "success");
        transit.client_type = Some("transit".into());
        store.insert(&transit).unwrap();

        let (rows, total) = store
            .query_logs(
                &LogFilter {
                    status: Some("failed".into()),
                    ..LogFilter::default()
                },
                LogSort::default(),
                LogPage::default(),
            )
            .unwrap();
        assert_eq!(total, 1);
        assert_eq!(rows[0].template_id.as_deref(), Some("b"));

        let (rows, total) = store
            .query_logs(
                &LogFilter {
                    client_type: Some("transit".into()),
                    ..LogFilter::default()
                },
                LogSort::default(),
                LogPage::default(),
            )
            .unwrap();
        assert_eq!(total, 1);
        assert_eq!(rows[0].template_id.as_deref(), Some("c"));
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn log_query_rejects_nonsense_pagination() {
        let (path, store) = temp_db("badpage");
        for page in [
            LogPage { current_page: 1, page_size: 0 },
            LogPage { current_page: 1, page_size: 5000 },
            LogPage { current_page: 0, page_size: 20 },
        ] {
            assert!(matches!(
                store.query_logs(&LogFilter::default(), LogSort::default(), page),
                Err(DbError::InvalidQuery(_))
            ));
        }
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn reprint_row_includes_the_data_column() {
        let (path, store) = temp_db("reprint");
        let id = store.insert(&entry("tpl-1", "success")).unwrap();
        let full = store.get_for_reprint(id).unwrap().expect("row must exist");
        assert_eq!(full.row.template_id.as_deref(), Some("tpl-1"));
        assert!(full.data.as_deref().unwrap().contains("中文"));
        assert!(store.get_for_reprint(id + 999).unwrap().is_none());
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn clear_removes_every_row() {
        let (path, store) = temp_db("clear");
        store.insert(&entry("a", "success")).unwrap();
        store.insert(&entry("b", "success")).unwrap();
        assert_eq!(store.clear().unwrap(), 2);
        assert!(store.query_status(&[]).unwrap().is_empty());
        std::fs::remove_dir_all(path.parent().unwrap()).ok();
    }

    #[test]
    fn conditions_are_whitelisted() {
        let f = filter_from_conditions(
            &[
                "timestamp >= ?".to_string(),
                "timestamp <= ?".to_string(),
                "clientType = ?".to_string(),
                "status = ?".to_string(),
            ],
            &[
                Json::String("2024-01-01 00:00:00".into()),
                Json::String("2024-01-02 00:00:00".into()),
                Json::String("local".into()),
                Json::String("failed".into()),
            ],
        )
        .unwrap();
        assert_eq!(f.from.as_deref(), Some("2024-01-01 00:00:00"));
        assert_eq!(f.to.as_deref(), Some("2024-01-02 00:00:00"));
        assert_eq!(f.client_type.as_deref(), Some("local"));
        assert_eq!(f.status.as_deref(), Some("failed"));

        // Anything the renderer invents must be refused.
        for bad in [
            "1=1 --",
            "printer = ?",
            "timestamp >= ? OR 1=1",
            "id = ?",
        ] {
            let err = filter_from_conditions(&[bad.to_string()], &[Json::String("x".into())])
                .unwrap_err();
            assert!(matches!(err, DbError::InvalidQuery(_)), "{bad} was accepted");
        }

        // Length mismatch is a bug in the caller, not a filter.
        assert!(filter_from_conditions(&["status = ?".into()], &[]).is_err());
    }

    #[test]
    fn sort_is_whitelisted() {
        let s = sort_from_request(Some("timestamp"), Some("descending"))
            .unwrap()
            .unwrap();
        assert_eq!(s.column, SortColumn::Timestamp);
        assert!(s.descending);

        let s = sort_from_request(Some("status"), Some("ascending"))
            .unwrap()
            .unwrap();
        assert_eq!(s.column, SortColumn::Status);
        assert!(!s.descending);

        assert!(sort_from_request(None, None).unwrap().is_none());
        assert!(sort_from_request(Some("timestamp"), None).unwrap().is_none());
        assert!(sort_from_request(Some("id"), Some("ascending")).is_err());
        assert!(sort_from_request(Some("timestamp"), Some("sideways")).is_err());
    }

    #[test]
    fn timestamps_render_in_plus_eight() {
        // 00:00:00 UTC is 08:00 in +08:00.
        assert_eq!(
            format_timestamp_for_display("2024-01-01 00:00:00"),
            "2024-01-01 08:00:00"
        );
        // Crossing midnight must roll the date.
        assert_eq!(
            format_timestamp_for_display("2024-01-01 20:30:15"),
            "2024-01-02 04:30:15"
        );
        // Unparseable input is passed through rather than mangled.
        assert_eq!(format_timestamp_for_display("not a date"), "not a date");
    }
}
