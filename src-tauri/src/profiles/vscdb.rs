use super::proto::{decode_oauth_token, decode_status};
use super::AccountSource;
use rusqlite::{Connection, ErrorCode, OpenFlags};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const MAX_STATUS: usize = 1_048_576;
const DB_BUSY_WAIT: Duration = Duration::from_millis(1500);
pub(super) const SESSION_KEYS: [&str; 2] = [
    "antigravityUnifiedStateSync.oauthToken",
    "antigravityUnifiedStateSync.userStatus",
];
pub(super) const DB_HOSTS: [(&str, &str); 3] = [
    ("Antigravity IDE", "Antigravity IDE"),
    ("Code", "VS Code"),
    ("Code - Insiders", "VS Code Insiders"),
];

fn host_label_for(path: &Path) -> &'static str {
    let text = path.to_string_lossy();
    for (folder, label) in DB_HOSTS {
        if text.contains(&format!("{folder}{}User", std::path::MAIN_SEPARATOR))
            || text.contains(&format!("{folder}/User"))
        {
            return label;
        }
    }
    "Application"
}

fn friendly_sqlite_error(path: &Path, action: &str, error: rusqlite::Error) -> String {
    let host = host_label_for(path);
    if let rusqlite::Error::SqliteFailure(ref raw, _) = error {
        if matches!(raw.code, ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) {
            return format!(
                "{host} is currently using its session database. Close {host} and try again."
            );
        }
    }
    format!("Could not {action} {host} session database ({error})")
}

pub(super) fn db_mtimes(config_root: Option<&Path>) -> Vec<(PathBuf, Option<SystemTime>)> {
    let mut out = Vec::new();
    if let Some(cfg) = config_root {
        for (host, _) in DB_HOSTS {
            let path = cfg.join(host).join("User/globalStorage/state.vscdb");
            let mtime = path.metadata().ok().and_then(|m| m.modified().ok());
            out.push((path, mtime));
        }
    }
    out
}

pub(super) fn local_db_accounts(config_root: Option<&Path>) -> Vec<AccountSource> {
    let Some(root) = config_root else {
        return Vec::new();
    };
    let mut sources: Vec<_> = DB_HOSTS
        .iter()
        .map(|(host, _)| root.join(host).join("User/globalStorage/state.vscdb"))
        .filter_map(|path| Some((path.metadata().ok()?.modified().ok()?, path)))
        .collect();
    sources.sort_by(|left, right| right.0.cmp(&left.0));
    let mut statuses: Vec<AccountSource> = Vec::new();
    for (_, path) in sources {
        if let Some(status) = read_db_account(&path) {
            if !statuses.iter().any(|existing| existing.email == status.email) {
                statuses.push(status);
            }
        }
    }
    statuses
}

pub(super) fn agreed_status(statuses: &[AccountSource]) -> Option<&AccountSource> {
    let first = statuses.first()?;
    statuses
        .iter()
        .all(|status| status.email == first.email)
        .then_some(first)
}

pub(super) fn read_db_account(path: &Path) -> Option<AccountSource> {
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    connection.busy_timeout(DB_BUSY_WAIT).ok()?;
    let encoded: String = connection
        .query_row(
            "SELECT value FROM ItemTable WHERE key = ?1 AND length(value) <= ?2",
            rusqlite::params![SESSION_KEYS[1], MAX_STATUS as i64],
            |row| row.get(0),
        )
        .ok()?;
    let decoded = decode_status(&encoded)?;
    let mut account = AccountSource {
        email: decoded.email,
        name: decoded.name,
        picture: decoded.picture,
        plan: decoded.plan,
        ..Default::default()
    };
    if let Ok(oauth_encoded) = connection.query_row::<String, _, _>(
        "SELECT value FROM ItemTable WHERE key = ?1 AND length(value) <= ?2",
        rusqlite::params![SESSION_KEYS[0], MAX_STATUS as i64],
        |row| row.get(0),
    ) {
        if let Some((access, refresh)) = decode_oauth_token(&oauth_encoded) {
            account.access_token = access;
            account.refresh_token = refresh;
        }
    }
    Some(account)
}

pub(super) fn read_db_session_keys(path: &Path, expected_email: &str) -> Option<HashMap<String, String>> {
    if !path.is_file() {
        return None;
    }
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    conn.busy_timeout(DB_BUSY_WAIT).ok()?;
    let status_val: String = conn
        .query_row(
            "SELECT value FROM ItemTable WHERE key = ?1 AND length(value) <= ?2",
            rusqlite::params![SESSION_KEYS[1], MAX_STATUS as i64],
            |row| row.get(0),
        )
        .ok()?;
    let decoded = decode_status(&status_val)?;
    if decoded.email != expected_email {
        return None;
    }
    let mut map = HashMap::new();
    map.insert(SESSION_KEYS[1].to_owned(), status_val);
    if let Ok(oauth_val) = conn.query_row::<String, _, _>(
        "SELECT value FROM ItemTable WHERE key = ?1 AND length(value) <= ?2",
        rusqlite::params![SESSION_KEYS[0], MAX_STATUS as i64],
        |row| row.get(0),
    ) {
        map.insert(SESSION_KEYS[0].to_owned(), oauth_val);
    }
    Some(map)
}

pub(super) fn snapshot_db_keys(path: &Path) -> Result<HashMap<String, Option<String>>, String> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|error| friendly_sqlite_error(path, "read", error))?;
    conn.busy_timeout(DB_BUSY_WAIT)
        .map_err(|error| friendly_sqlite_error(path, "lock", error))?;
    let mut out = HashMap::new();
    for key in SESSION_KEYS {
        let existing = conn
            .query_row::<String, _, _>(
                "SELECT value FROM ItemTable WHERE key = ?1 AND length(value) <= ?2",
                rusqlite::params![key, MAX_STATUS as i64],
                |row| row.get(0),
            )
            .ok();
        out.insert(key.to_owned(), existing);
    }
    Ok(out)
}

pub(super) fn restore_db_snapshot(
    path: &Path,
    rows: &HashMap<String, Option<String>>,
) -> Result<(), String> {
    let conn =
        Connection::open(path).map_err(|error| friendly_sqlite_error(path, "open", error))?;
    conn.busy_timeout(DB_BUSY_WAIT)
        .map_err(|error| friendly_sqlite_error(path, "lock", error))?;
    for (key, maybe_val) in rows {
        match maybe_val {
            Some(val) => {
                conn.execute(
                    "INSERT OR REPLACE INTO ItemTable (key, value) VALUES (?1, ?2)",
                    rusqlite::params![key, val],
                )
                .map_err(|error| friendly_sqlite_error(path, "restore", error))?;
            }
            None => {
                conn.execute(
                    "DELETE FROM ItemTable WHERE key = ?1",
                    rusqlite::params![key],
                )
                .map_err(|error| friendly_sqlite_error(path, "restore", error))?;
            }
        }
    }
    Ok(())
}

pub(super) fn restore_db_session_keys(path: &Path, keys: &HashMap<String, String>) -> Result<(), String> {
    let conn =
        Connection::open(path).map_err(|error| friendly_sqlite_error(path, "open", error))?;
    conn.busy_timeout(DB_BUSY_WAIT)
        .map_err(|error| friendly_sqlite_error(path, "lock", error))?;
    for key in SESSION_KEYS {
        if let Some(value) = keys.get(key) {
            conn.execute(
                "INSERT OR REPLACE INTO ItemTable (key, value) VALUES (?1, ?2)",
                rusqlite::params![key, value],
            )
            .map_err(|error| friendly_sqlite_error(path, "update", error))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profiles::proto::test_fixtures::{oauth_fixture, status_fixture};
    use crate::profiles::Profile;
    use std::fs;

    #[test]
    fn reads_only_the_profile_record() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("state.vscdb");
        let connection = Connection::open(&path).unwrap();
        connection
            .execute("CREATE TABLE ItemTable(key TEXT PRIMARY KEY, value TEXT)", [])
            .unwrap();
        connection
            .execute(
                "INSERT INTO ItemTable VALUES (?1, ?2)",
                [SESSION_KEYS[1], &status_fixture(b"userStatusSentinelKey")],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO ItemTable VALUES (?1, ?2)",
                [SESSION_KEYS[0], &oauth_fixture()],
            )
            .unwrap();
        connection
            .execute("INSERT INTO ItemTable VALUES ('unrelated', 'invalid')", [])
            .unwrap();
        let before = fs::read(&path).unwrap();
        let status = read_db_account(&path).unwrap();
        assert_eq!(status.email, "example@example.test");
        assert_eq!(status.name.as_deref(), Some("Example Name"));
        assert_eq!(status.plan.as_deref(), Some("Google AI Pro"));
        assert_eq!(
            status.access_token.as_deref(),
            Some("ya29.example_access_token")
        );
        assert_eq!(
            status.refresh_token.as_deref(),
            Some("1//example_refresh_token")
        );
        assert!(serde_json::to_value(Profile::default())
            .unwrap()
            .get("usage")
            .is_none());
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn does_not_select_an_account_when_hosts_disagree() {
        let s1 = decode_status(&status_fixture(b"userStatusSentinelKey")).unwrap();
        let first = AccountSource {
            email: s1.email,
            ..Default::default()
        };
        let mut second = first.clone();
        assert!(agreed_status(std::slice::from_ref(&first)).is_some());
        second.email = "another@example.test".into();
        assert!(agreed_status(&[first, second]).is_none());
    }

    #[test]
    fn rolls_back_db_snapshot_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("state.vscdb");
        let conn = Connection::open(&db).unwrap();
        conn.execute("CREATE TABLE ItemTable(key TEXT PRIMARY KEY, value TEXT)", [])
            .unwrap();
        conn.execute(
            "INSERT INTO ItemTable VALUES (?1, ?2)",
            [SESSION_KEYS[1], &status_fixture(b"userStatusSentinelKey")],
        )
        .unwrap();
        drop(conn);

        let snap = snapshot_db_keys(&db).unwrap();
        let mut replacement = HashMap::new();
        replacement.insert(SESSION_KEYS[1].to_owned(), String::from("overwritten"));
        restore_db_session_keys(&db, &replacement).unwrap();
        restore_db_snapshot(&db, &snap).unwrap();

        let restored = read_db_account(&db).unwrap();
        assert_eq!(restored.email, "example@example.test");
    }
}
