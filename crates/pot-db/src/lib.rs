//! Media library storage, the Linux-port counterpart of PotMPV's
//! `MediaDB` (recent files, resume points, bookmarks, playlists and watch
//! statistics).
//!
//! One SQLite database under the XDG data directory holds everything. The
//! player opens it lazily: if SQLite or the directory is unavailable,
//! playback still works and the database features simply report an error.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension};

#[derive(Debug, Clone, PartialEq)]
pub struct RecentEntry {
    pub path: String,
    pub title: String,
    pub duration_ms: u64,
    pub position_ms: u64,
    pub last_played: u64,
    pub play_count: u64,
    pub finished: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Bookmark {
    pub id: i64,
    pub path: String,
    pub position_ms: u64,
    pub label: String,
    pub created_at: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlaylistRow {
    pub id: i64,
    pub name: String,
    pub items: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DayStat {
    pub day: String,
    pub seconds: u64,
    pub plays: u64,
}

pub struct MediaDb {
    conn: Connection,
    path: PathBuf,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Default database location: `$POT_DB`, else
/// `$XDG_DATA_HOME/pot/mediadb.sqlite`, else `~/.local/share/pot/...`.
pub fn default_path() -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os("POT_DB") {
        return Ok(PathBuf::from(path));
    }
    let base = if let Some(data) = std::env::var_os("XDG_DATA_HOME") {
        PathBuf::from(data)
    } else if let Some(home) = std::env::var_os("HOME") {
        PathBuf::from(home).join(".local/share")
    } else {
        return Err("cannot locate a data directory (set HOME or POT_DB)".into());
    };
    Ok(base.join("pot/mediadb.sqlite"))
}

impl MediaDb {
    pub fn open_default() -> Result<Self, String> {
        let path = default_path()?;
        Self::open(&path)
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        let conn = Connection::open(path)
            .map_err(|e| format!("cannot open media database {}: {e}", path.display()))?;
        let db = Self {
            conn,
            path: path.to_path_buf(),
        };
        db.migrate()?;
        Ok(db)
    }

    /// In-memory database, used by tests and `pot db --temporary`.
    pub fn in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory()
            .map_err(|e| format!("cannot open in-memory database: {e}"))?;
        let db = Self {
            conn,
            path: PathBuf::from(":memory:"),
        };
        db.migrate()?;
        Ok(db)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn migrate(&self) -> Result<(), String> {
        self.conn
            .execute_batch(
                "PRAGMA foreign_keys = ON;
                 CREATE TABLE IF NOT EXISTS files (
                     path TEXT PRIMARY KEY,
                     title TEXT NOT NULL DEFAULT '',
                     duration_ms INTEGER NOT NULL DEFAULT 0,
                     size_bytes INTEGER NOT NULL DEFAULT 0,
                     last_played INTEGER NOT NULL DEFAULT 0,
                     play_count INTEGER NOT NULL DEFAULT 0,
                     resume_ms INTEGER NOT NULL DEFAULT 0,
                     finished INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE TABLE IF NOT EXISTS bookmarks (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     path TEXT NOT NULL,
                     position_ms INTEGER NOT NULL,
                     label TEXT NOT NULL DEFAULT '',
                     created_at INTEGER NOT NULL,
                     UNIQUE(path, position_ms)
                 );
                 CREATE TABLE IF NOT EXISTS playlists (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     name TEXT NOT NULL UNIQUE,
                     created_at INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS playlist_items (
                     id INTEGER PRIMARY KEY AUTOINCREMENT,
                     playlist_id INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
                     path TEXT NOT NULL,
                     position INTEGER NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS stats (
                     day TEXT PRIMARY KEY,
                     seconds INTEGER NOT NULL DEFAULT 0,
                     plays INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE INDEX IF NOT EXISTS idx_files_recent ON files(last_played DESC);
                 CREATE INDEX IF NOT EXISTS idx_bookmarks_path ON bookmarks(path);",
            )
            .map_err(|e| format!("cannot initialise media database: {e}"))
    }

    /// Record that a file was opened (PotMPV's "recent files").
    pub fn record_open(&self, path: &str, duration_ms: u64) -> Result<(), String> {
        let title = Path::new(path)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string());
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0) as i64;
        self.conn
            .execute(
                "INSERT INTO files(path, title, duration_ms, size_bytes, last_played, play_count)
                 VALUES (?1, ?2, ?3, ?4, ?5, 1)
                 ON CONFLICT(path) DO UPDATE SET
                     title = excluded.title,
                     duration_ms = CASE WHEN excluded.duration_ms > 0 THEN excluded.duration_ms ELSE files.duration_ms END,
                     size_bytes = excluded.size_bytes,
                     last_played = excluded.last_played,
                     play_count = files.play_count + 1",
                params![path, title, duration_ms as i64, size, now() as i64],
            )
            .map_err(|e| format!("cannot record playback: {e}"))?;
        self.add_play_for_today()
    }

    /// Save a resume position. Positions in the first 5 seconds are treated
    /// as "not really started" and cleared; within 10 seconds of the end the
    /// file is marked finished and the resume point cleared.
    pub fn save_resume(
        &self,
        path: &str,
        position_ms: u64,
        duration_ms: u64,
    ) -> Result<(), String> {
        let resume = if position_ms < 5_000 {
            0
        } else if duration_ms > 0 && position_ms + 10_000 >= duration_ms {
            0
        } else {
            position_ms
        };
        let finished = if duration_ms > 0 && position_ms + 10_000 >= duration_ms {
            1
        } else {
            0
        };
        self.conn
            .execute(
                "UPDATE files SET resume_ms = ?2, finished = ?3,
                 duration_ms = CASE WHEN ?4 > 0 THEN ?4 ELSE duration_ms END
                 WHERE path = ?1",
                params![path, resume as i64, finished, duration_ms as i64],
            )
            .map_err(|e| format!("cannot save resume position: {e}"))?;
        Ok(())
    }

    pub fn resume_for(&self, path: &str) -> Result<Option<u64>, String> {
        self.conn
            .query_row(
                "SELECT resume_ms FROM files WHERE path = ?1",
                params![path],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map_err(|e| format!("cannot read resume position: {e}"))
            .map(|v| v.filter(|ms| *ms > 0).map(|ms| ms as u64))
    }

    /// (resume_ms, duration_ms, finished) if the file was opened before.
    pub fn watched_info(&self, path: &str) -> Option<(u64, u64, bool)> {
        self.conn
            .query_row(
                "SELECT resume_ms, duration_ms, finished, play_count FROM files WHERE path = ?1",
                params![path],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)? as u64,
                        row.get::<_, i64>(1)? as u64,
                        row.get::<_, i64>(2)? != 0,
                        row.get::<_, i64>(3)? as u64,
                    ))
                },
            )
            .optional()
            .ok()
            .flatten()
            .filter(|(_, _, _, plays)| *plays > 0)
            .map(|(r, d, f, _)| (r, d, f))
    }

    pub fn clear_resume(&self, path: &str) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE files SET resume_ms = 0, finished = 0 WHERE path = ?1",
                params![path],
            )
            .map_err(|e| format!("cannot clear resume position: {e}"))?;
        Ok(())
    }

    pub fn recent(&self, limit: usize) -> Result<Vec<RecentEntry>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT path, title, duration_ms, resume_ms, last_played, play_count, finished
                 FROM files WHERE last_played > 0 ORDER BY last_played DESC LIMIT ?1",
            )
            .map_err(|e| format!("cannot query recent files: {e}"))?;
        let rows = stmt
            .query_map(params![limit as i64], |row| {
                Ok(RecentEntry {
                    path: row.get(0)?,
                    title: row.get(1)?,
                    duration_ms: row.get::<_, i64>(2)? as u64,
                    position_ms: row.get::<_, i64>(3)? as u64,
                    last_played: row.get::<_, i64>(4)? as u64,
                    play_count: row.get::<_, i64>(5)? as u64,
                    finished: row.get::<_, i64>(6)? != 0,
                })
            })
            .map_err(|e| format!("cannot read recent files: {e}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("cannot read recent files: {e}"))
    }

    pub fn file_count(&self) -> Result<u64, String> {
        self.conn
            .query_row("SELECT COUNT(*) FROM files", [], |row| row.get::<_, i64>(0))
            .map(|n| n as u64)
            .map_err(|e| format!("cannot count files: {e}"))
    }

    pub fn add_bookmark(&self, path: &str, position_ms: u64, label: &str) -> Result<i64, String> {
        self.conn
            .execute(
                "INSERT INTO bookmarks(path, position_ms, label, created_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(path, position_ms) DO UPDATE SET label = excluded.label",
                params![path, position_ms as i64, label, now() as i64],
            )
            .map_err(|e| format!("cannot add bookmark: {e}"))?;
        self.conn
            .query_row(
                "SELECT id FROM bookmarks WHERE path = ?1 AND position_ms = ?2",
                params![path, position_ms as i64],
                |row| row.get(0),
            )
            .map_err(|e| format!("cannot read bookmark: {e}"))
    }

    pub fn bookmarks(&self, path: &str) -> Result<Vec<Bookmark>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT id, path, position_ms, label, created_at FROM bookmarks
                 WHERE path = ?1 ORDER BY position_ms",
            )
            .map_err(|e| format!("cannot query bookmarks: {e}"))?;
        let rows = stmt
            .query_map(params![path], |row| {
                Ok(Bookmark {
                    id: row.get(0)?,
                    path: row.get(1)?,
                    position_ms: row.get::<_, i64>(2)? as u64,
                    label: row.get(3)?,
                    created_at: row.get::<_, i64>(4)? as u64,
                })
            })
            .map_err(|e| format!("cannot read bookmarks: {e}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("cannot read bookmarks: {e}"))
    }

    pub fn remove_bookmark(&self, id: i64) -> Result<bool, String> {
        self.conn
            .execute("DELETE FROM bookmarks WHERE id = ?1", params![id])
            .map(|n| n > 0)
            .map_err(|e| format!("cannot remove bookmark: {e}"))
    }

    pub fn create_playlist(&self, name: &str) -> Result<i64, String> {
        self.conn
            .execute(
                "INSERT INTO playlists(name, created_at) VALUES (?1, ?2)
                 ON CONFLICT(name) DO NOTHING",
                params![name, now() as i64],
            )
            .map_err(|e| format!("cannot create playlist: {e}"))?;
        self.conn
            .query_row(
                "SELECT id FROM playlists WHERE name = ?1",
                params![name],
                |row| row.get(0),
            )
            .map_err(|e| format!("cannot read playlist: {e}"))
    }

    pub fn add_to_playlist(&self, name: &str, path: &str) -> Result<(), String> {
        let id = self.create_playlist(name)?;
        let position: i64 = self
            .conn
            .query_row(
                "SELECT COALESCE(MAX(position), 0) + 1 FROM playlist_items WHERE playlist_id = ?1",
                params![id],
                |row| row.get(0),
            )
            .map_err(|e| format!("cannot append to playlist: {e}"))?;
        self.conn
            .execute(
                "INSERT INTO playlist_items(playlist_id, path, position) VALUES (?1, ?2, ?3)",
                params![id, path, position],
            )
            .map_err(|e| format!("cannot append to playlist: {e}"))?;
        Ok(())
    }

    pub fn playlists(&self) -> Result<Vec<PlaylistRow>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT p.id, p.name, COUNT(i.id) FROM playlists p
                 LEFT JOIN playlist_items i ON i.playlist_id = p.id
                 GROUP BY p.id ORDER BY p.name",
            )
            .map_err(|e| format!("cannot query playlists: {e}"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok(PlaylistRow {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    items: row.get::<_, i64>(2)? as u64,
                })
            })
            .map_err(|e| format!("cannot read playlists: {e}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("cannot read playlists: {e}"))
    }

    pub fn playlist_items(&self, name: &str) -> Result<Vec<String>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT i.path FROM playlist_items i
                 JOIN playlists p ON p.id = i.playlist_id
                 WHERE p.name = ?1 ORDER BY i.position",
            )
            .map_err(|e| format!("cannot query playlist items: {e}"))?;
        let rows = stmt
            .query_map(params![name], |row| row.get::<_, String>(0))
            .map_err(|e| format!("cannot read playlist items: {e}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("cannot read playlist items: {e}"))
    }

    pub fn add_watch_seconds(&self, seconds: u64) -> Result<(), String> {
        if seconds == 0 {
            return Ok(());
        }
        self.conn
            .execute(
                "INSERT INTO stats(day, seconds, plays) VALUES (?1, ?2, 0)
                 ON CONFLICT(day) DO UPDATE SET seconds = seconds + excluded.seconds",
                params![today(), seconds as i64],
            )
            .map_err(|e| format!("cannot record watch time: {e}"))?;
        Ok(())
    }

    fn add_play_for_today(&self) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO stats(day, seconds, plays) VALUES (?1, 0, 1)
                 ON CONFLICT(day) DO UPDATE SET plays = plays + 1",
                params![today()],
            )
            .map_err(|e| format!("cannot record play count: {e}"))?;
        Ok(())
    }

    /// All stats rows, newest day first.
    pub fn stats(&self) -> Result<Vec<DayStat>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT day, seconds, plays FROM stats ORDER BY day DESC")
            .map_err(|e| format!("cannot query stats: {e}"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok(DayStat {
                    day: row.get(0)?,
                    seconds: row.get::<_, i64>(1)? as u64,
                    plays: row.get::<_, i64>(2)? as u64,
                })
            })
            .map_err(|e| format!("cannot read stats: {e}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("cannot read stats: {e}"))
    }

    pub fn total_watch_seconds(&self) -> Result<u64, String> {
        self.conn
            .query_row("SELECT COALESCE(SUM(seconds), 0) FROM stats", [], |row| {
                row.get::<_, i64>(0)
            })
            .map(|n| n as u64)
            .map_err(|e| format!("cannot total watch time: {e}"))
    }
}

fn today() -> String {
    // Civil date from the Unix day count (Howard Hinnant's algorithm), so the
    // crate needs no chrono/time dependency.
    let days = (now() / 86_400) as i64;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_and_resume_round_trip() {
        let db = MediaDb::in_memory().unwrap();
        let dir = std::env::temp_dir().join(format!("pot-db-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("movie.mkv");
        std::fs::write(&file, b"x").unwrap();
        let key = file.to_string_lossy().to_string();

        db.record_open(&key, 120_000).unwrap();
        db.save_resume(&key, 42_000, 120_000).unwrap();
        assert_eq!(db.resume_for(&key).unwrap(), Some(42_000));

        let recent = db.recent(10).unwrap();
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].position_ms, 42_000);
        assert_eq!(recent[0].play_count, 1);

        // Near the end clears the resume point and marks finished.
        db.save_resume(&key, 118_000, 120_000).unwrap();
        assert_eq!(db.resume_for(&key).unwrap(), None);
        assert!(db.recent(1).unwrap()[0].finished);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bookmarks_are_deduplicated() {
        let db = MediaDb::in_memory().unwrap();
        let a = db.add_bookmark("f.mkv", 1000, "start").unwrap();
        let b = db.add_bookmark("f.mkv", 1000, "renamed").unwrap();
        assert_eq!(a, b);
        let list = db.bookmarks("f.mkv").unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].label, "renamed");
        assert!(db.remove_bookmark(a).unwrap());
        assert!(db.bookmarks("f.mkv").unwrap().is_empty());
    }

    #[test]
    fn playlists_keep_order() {
        let db = MediaDb::in_memory().unwrap();
        db.add_to_playlist("mix", "/a.mkv").unwrap();
        db.add_to_playlist("mix", "/b.mkv").unwrap();
        db.add_to_playlist("mix", "/c.mkv").unwrap();
        assert_eq!(
            db.playlist_items("mix").unwrap(),
            vec!["/a.mkv", "/b.mkv", "/c.mkv"]
        );
        assert_eq!(db.playlists().unwrap()[0].items, 3);
    }

    #[test]
    fn watch_stats_accumulate() {
        let db = MediaDb::in_memory().unwrap();
        db.add_watch_seconds(30).unwrap();
        db.add_watch_seconds(12).unwrap();
        assert_eq!(db.total_watch_seconds().unwrap(), 42);
        db.record_open("/x.mkv", 0).unwrap();
        assert_eq!(db.stats().unwrap()[0].plays, 1);
    }

    #[test]
    fn civil_date_is_plausible() {
        let day = today();
        assert_eq!(day.len(), 10);
        assert!(day.starts_with("20"), "{day}");
    }
}
