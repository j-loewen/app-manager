//! SQLite storage: overrides, user-added entries, update history and the
//! last scan (so the app shows something immediately on start).

use crate::identity::Override;
use crate::lists::{AppList, ListApp};
use crate::model::Package;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

pub struct Db {
    conn: Connection,
}

/// An app the user added by hand (a GitHub repo that is not found in the
/// registry, e.g. a portable ZIP app).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CustomEntry {
    pub fingerprint: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub id: i64,
    /// RFC 3339 local time.
    pub time: String,
    pub fingerprint: String,
    pub app: String,
    pub action: String,
    pub from_version: String,
    pub to_version: String,
    pub success: bool,
    pub message: String,
}

/// Overrides and custom entries, for backup and moving to another PC.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Export {
    pub format: u32,
    pub overrides: HashMap<String, Override>,
    pub custom_entries: Vec<CustomEntry>,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS overrides (
    fingerprint TEXT PRIMARY KEY,
    data        TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS custom_entries (
    fingerprint TEXT PRIMARY KEY,
    name        TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS history (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    time         TEXT NOT NULL,
    fingerprint  TEXT NOT NULL,
    app          TEXT NOT NULL,
    action       TEXT NOT NULL,
    from_version TEXT NOT NULL,
    to_version   TEXT NOT NULL,
    success      INTEGER NOT NULL,
    message      TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS lists (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    name        TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    created     TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS list_items (
    list_id  INTEGER NOT NULL,
    position INTEGER NOT NULL,
    key      TEXT NOT NULL,
    data     TEXT NOT NULL,
    PRIMARY KEY (list_id, key)
);
CREATE TABLE IF NOT EXISTS snapshot (
    id   INTEGER PRIMARY KEY CHECK (id = 1),
    data TEXT NOT NULL
);
";

impl Db {
    pub fn open(path: &Path) -> anyhow::Result<Db> {
        Self::init(Connection::open(path)?)
    }

    pub fn open_in_memory() -> anyhow::Result<Db> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> anyhow::Result<Db> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.execute_batch(SCHEMA)?;
        Ok(Db { conn })
    }

    pub fn overrides(&self) -> anyhow::Result<HashMap<String, Override>> {
        let mut stmt = self.conn.prepare("SELECT fingerprint, data FROM overrides")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut out = HashMap::new();
        for row in rows {
            let (fp, data) = row?;
            match serde_json::from_str(&data) {
                Ok(ov) => {
                    out.insert(fp, ov);
                }
                Err(e) => tracing::warn!("ignoring unreadable override for {fp}: {e}"),
            }
        }
        Ok(out)
    }

    /// Stores an override; a default override is removed instead.
    pub fn set_override(&self, fingerprint: &str, ov: &Override) -> anyhow::Result<()> {
        if *ov == Override::default() {
            self.conn.execute("DELETE FROM overrides WHERE fingerprint = ?1", [fingerprint])?;
        } else {
            self.conn.execute(
                "INSERT INTO overrides (fingerprint, data) VALUES (?1, ?2)
                 ON CONFLICT(fingerprint) DO UPDATE SET data = excluded.data",
                params![fingerprint, serde_json::to_string(ov)?],
            )?;
        }
        Ok(())
    }

    pub fn custom_entries(&self) -> anyhow::Result<Vec<CustomEntry>> {
        let mut stmt = self.conn.prepare("SELECT fingerprint, name FROM custom_entries ORDER BY name")?;
        let rows = stmt.query_map([], |r| Ok(CustomEntry { fingerprint: r.get(0)?, name: r.get(1)? }))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn add_custom_entry(&self, entry: &CustomEntry) -> anyhow::Result<()> {
        self.conn.execute(
            "INSERT INTO custom_entries (fingerprint, name) VALUES (?1, ?2)
             ON CONFLICT(fingerprint) DO UPDATE SET name = excluded.name",
            params![entry.fingerprint, entry.name],
        )?;
        Ok(())
    }

    pub fn remove_custom_entry(&self, fingerprint: &str) -> anyhow::Result<()> {
        self.conn.execute("DELETE FROM custom_entries WHERE fingerprint = ?1", [fingerprint])?;
        self.conn.execute("DELETE FROM overrides WHERE fingerprint = ?1", [fingerprint])?;
        Ok(())
    }

    pub fn add_history(&self, e: &HistoryEntry) -> anyhow::Result<()> {
        self.conn.execute(
            "INSERT INTO history (time, fingerprint, app, action, from_version, to_version, success, message)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![e.time, e.fingerprint, e.app, e.action, e.from_version, e.to_version, e.success, e.message],
        )?;
        // Keep the log bounded.
        self.conn
            .execute("DELETE FROM history WHERE id NOT IN (SELECT id FROM history ORDER BY id DESC LIMIT 2000)", [])?;
        Ok(())
    }

    pub fn history(&self, limit: usize) -> anyhow::Result<Vec<HistoryEntry>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, time, fingerprint, app, action, from_version, to_version, success, message
             FROM history ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit as i64], |r| {
            Ok(HistoryEntry {
                id: r.get(0)?,
                time: r.get(1)?,
                fingerprint: r.get(2)?,
                app: r.get(3)?,
                action: r.get(4)?,
                from_version: r.get(5)?,
                to_version: r.get(6)?,
                success: r.get(7)?,
                message: r.get(8)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn clear_history(&self) -> anyhow::Result<()> {
        self.conn.execute("DELETE FROM history", [])?;
        Ok(())
    }

    pub fn save_snapshot(&self, packages: &[Package]) -> anyhow::Result<()> {
        self.conn.execute(
            "INSERT INTO snapshot (id, data) VALUES (1, ?1) ON CONFLICT(id) DO UPDATE SET data = excluded.data",
            [serde_json::to_string(packages)?],
        )?;
        Ok(())
    }

    pub fn snapshot(&self) -> anyhow::Result<Vec<Package>> {
        let data: Option<String> =
            self.conn.query_row("SELECT data FROM snapshot WHERE id = 1", [], |r| r.get(0)).optional()?;
        Ok(data.and_then(|d| serde_json::from_str(&d).ok()).unwrap_or_default())
    }

    /// All lists with their apps, by name.
    pub fn lists(&self) -> anyhow::Result<Vec<AppList>> {
        let mut stmt =
            self.conn.prepare("SELECT id, name, description, created FROM lists ORDER BY name COLLATE NOCASE, id")?;
        let mut lists: Vec<AppList> = stmt
            .query_map([], |r| {
                Ok(AppList {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    description: r.get(2)?,
                    created: r.get(3)?,
                    apps: Vec::new(),
                })
            })?
            .collect::<Result<_, _>>()?;
        let mut items = self.conn.prepare("SELECT data FROM list_items WHERE list_id = ?1 ORDER BY position")?;
        for list in &mut lists {
            for data in items.query_map([list.id], |r| r.get::<_, String>(0))? {
                match serde_json::from_str::<ListApp>(&data?) {
                    Ok(app) => list.apps.push(app),
                    Err(e) => tracing::warn!("ignoring an unreadable app in list {}: {e}", list.name),
                }
            }
        }
        Ok(lists)
    }

    pub fn create_list(&self, name: &str, description: &str, created: &str) -> anyhow::Result<i64> {
        self.conn.execute(
            "INSERT INTO lists (name, description, created) VALUES (?1, ?2, ?3)",
            params![name, description, created],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn rename_list(&self, id: i64, name: &str, description: &str) -> anyhow::Result<()> {
        self.conn
            .execute("UPDATE lists SET name = ?2, description = ?3 WHERE id = ?1", params![id, name, description])?;
        Ok(())
    }

    pub fn delete_list(&mut self, id: i64) -> anyhow::Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM list_items WHERE list_id = ?1", [id])?;
        tx.execute("DELETE FROM lists WHERE id = ?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    /// Adds an app at the end of a list, or replaces the entry of the same
    /// app (keeping its place). Returns false when the list does not exist.
    pub fn add_to_list(&self, id: i64, app: &ListApp) -> anyhow::Result<bool> {
        let exists: Option<i64> =
            self.conn.query_row("SELECT id FROM lists WHERE id = ?1", [id], |r| r.get(0)).optional()?;
        if exists.is_none() {
            return Ok(false);
        }
        let next: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(position), -1) + 1 FROM list_items WHERE list_id = ?1",
            [id],
            |r| r.get(0),
        )?;
        self.conn.execute(
            "INSERT INTO list_items (list_id, position, key, data) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(list_id, key) DO UPDATE SET data = excluded.data",
            params![id, next, app.key_lower(), serde_json::to_string(app)?],
        )?;
        Ok(true)
    }

    pub fn remove_from_list(&self, id: i64, key: &str) -> anyhow::Result<()> {
        self.conn.execute("DELETE FROM list_items WHERE list_id = ?1 AND key = ?2", params![id, key.to_lowercase()])?;
        Ok(())
    }

    pub fn export(&self) -> anyhow::Result<Export> {
        Ok(Export { format: 1, overrides: self.overrides()?, custom_entries: self.custom_entries()? })
    }

    /// Merges an export into the database (entries with the same
    /// fingerprint are replaced).
    pub fn import(&mut self, data: &Export) -> anyhow::Result<usize> {
        let tx = self.conn.transaction()?;
        for e in &data.custom_entries {
            tx.execute(
                "INSERT INTO custom_entries (fingerprint, name) VALUES (?1, ?2)
                 ON CONFLICT(fingerprint) DO UPDATE SET name = excluded.name",
                params![e.fingerprint, e.name],
            )?;
        }
        for (fp, ov) in &data.overrides {
            tx.execute(
                "INSERT INTO overrides (fingerprint, data) VALUES (?1, ?2)
                 ON CONFLICT(fingerprint) DO UPDATE SET data = excluded.data",
                params![fp, serde_json::to_string(ov)?],
            )?;
        }
        tx.commit()?;
        Ok(data.overrides.len() + data.custom_entries.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::{SourceBinding, UpdatePolicy};

    #[test]
    fn overrides_roundtrip_and_default_deletes() {
        let db = Db::open_in_memory().unwrap();
        let ov = Override { policy: UpdatePolicy::Auto, binding: SourceBinding::Unlinked, ..Default::default() };
        db.set_override("arp:user:Magpie", &ov).unwrap();
        assert_eq!(db.overrides().unwrap().get("arp:user:Magpie"), Some(&ov));
        db.set_override("arp:user:Magpie", &Override::default()).unwrap();
        assert!(db.overrides().unwrap().is_empty());
    }

    #[test]
    fn history_newest_first() {
        let db = Db::open_in_memory().unwrap();
        for i in 0..3 {
            db.add_history(&HistoryEntry {
                id: 0,
                time: format!("t{i}"),
                fingerprint: "fp".into(),
                app: "App".into(),
                action: "update".into(),
                from_version: "1".into(),
                to_version: "2".into(),
                success: i != 1,
                message: String::new(),
            })
            .unwrap();
        }
        let h = db.history(10).unwrap();
        assert_eq!(h.len(), 3);
        assert_eq!(h[0].time, "t2");
        assert!(!h[1].success);
    }

    #[test]
    fn lists_keep_their_apps_in_order() {
        let mut db = Db::open_in_memory().unwrap();
        let b = db.create_list("Work", "", "2026-12-22").unwrap();
        let a = db.create_list("apps", "mine", "2026-12-22").unwrap();
        assert!(db.add_to_list(b, &ListApp::winget("Git.Git", "Git")).unwrap());
        assert!(db.add_to_list(b, &ListApp::github("a/b", "B")).unwrap());
        // The same app again replaces its entry in place.
        assert!(db.add_to_list(b, &ListApp::winget("git.git", "Git (renamed)")).unwrap());
        assert!(!db.add_to_list(999, &ListApp::winget("X.Y", "X")).unwrap(), "no such list");

        let lists = db.lists().unwrap();
        assert_eq!(lists.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["apps", "Work"], "by name, any case");
        assert_eq!(lists[0].description, "mine");
        let work = &lists[1];
        assert_eq!(work.apps.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["Git (renamed)", "B"]);

        db.remove_from_list(b, "WINGET:GIT.GIT").unwrap();
        db.rename_list(a, "Apps", "").unwrap();
        db.delete_list(b).unwrap();
        let lists = db.lists().unwrap();
        assert_eq!(lists.len(), 1);
        assert_eq!(lists[0].name, "Apps");
        let left: i64 = db.conn.query_row("SELECT COUNT(*) FROM list_items", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0, "a deleted list takes its apps along");
    }

    #[test]
    fn export_import() {
        let db = Db::open_in_memory().unwrap();
        db.add_custom_entry(&CustomEntry { fingerprint: "github:a/b".into(), name: "B".into() }).unwrap();
        db.set_override("github:a/b", &Override { hidden: true, ..Default::default() }).unwrap();
        let export = db.export().unwrap();

        let mut other = Db::open_in_memory().unwrap();
        assert_eq!(other.import(&export).unwrap(), 2);
        assert_eq!(other.export().unwrap(), export);
    }

    #[test]
    fn snapshot_roundtrip() {
        let db = Db::open_in_memory().unwrap();
        assert!(db.snapshot().unwrap().is_empty());
        let p = vec![Package { fingerprint: "x".into(), name: "X".into(), ..Default::default() }];
        db.save_snapshot(&p).unwrap();
        assert_eq!(db.snapshot().unwrap(), p);
    }
}
