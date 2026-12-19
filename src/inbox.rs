use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};
use std::{collections::HashSet, time::Duration};
use url::Url;

#[derive(Debug, Clone)]
pub struct Link {
    pub meta: Option<crate::discovery::Meta>,
    pub url: String,
    pub title: String,
    pub soundcloud_id: Option<String>,
}

impl Link {
    pub fn parse(raw: &str) -> Result<Self> {
        let mut url = Url::parse(raw.trim())?;
        ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none(),
            "expected an http or https URL without credentials"
        );
        // Preserve identity parameters such as Apple Music's i= and YouTube's v=.
        if let Some(query) = url.query() {
            let sc = matches!(
                url.host_str(),
                Some("soundcloud.com" | "www.soundcloud.com")
            );
            let kept = query
                .split('&')
                .filter(|s| {
                    let key = s.split('=').next().unwrap_or("");
                    !key.starts_with("utm_") && !(sc && key == "si")
                })
                .collect::<Vec<_>>()
                .join("&");
            url.set_query((!kept.is_empty()).then_some(&kept));
        }
        let label = format!("{}{}", url.host_str().unwrap(), url.path());
        Ok(Self {
            meta: None,
            url: url.into(),
            title: label,
            soundcloud_id: None,
        })
    }
}

#[derive(Debug, Clone)]
pub struct Item {
    pub id: i64,
    pub title: String,
    pub url: String,
    pub liked: bool,
    pub shared: bool,
}

impl Item {
    pub fn source(&self) -> &'static str {
        match (self.liked, self.shared) {
            (true, true) => "Both",
            (true, false) => "Likes",
            _ => "Shared",
        }
    }
}

// Only retry the lock acquisition or an idempotent SQL statement. Never
// repeat a network request, a file publish or a Rekordbox write.
pub fn retry_busy<T>(mut f: impl FnMut() -> rusqlite::Result<T>) -> Result<T> {
    for delay in [60, 180] {
        match f() {
            Err(e)
                if matches!(
                    e.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
                ) =>
            {
                std::thread::sleep(Duration::from_millis(delay));
            }
            result => return Ok(result?),
        }
    }
    Ok(f()?)
}

pub struct Inbox(pub(crate) Connection);

impl Inbox {
    // Reserve the writer before reading the approval/inventory snapshot.
    // A deferred read-to-write upgrade can fail immediately despite busy_timeout.
    pub fn writer(&self) -> Result<rusqlite::Transaction<'_>> {
        retry_busy(|| {
            rusqlite::Transaction::new_unchecked(&self.0, rusqlite::TransactionBehavior::Immediate)
        })
    }

    pub fn init(db: Connection) -> Result<Self> {
        db.busy_timeout(Duration::from_secs(3))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS inbox (
                id INTEGER PRIMARY KEY,
                title TEXT NOT NULL,
                url TEXT UNIQUE NOT NULL,
                soundcloud_id TEXT UNIQUE,
                shared INTEGER NOT NULL,
                discovered_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
            );
            CREATE TABLE IF NOT EXISTS like_order (
                soundcloud_id TEXT PRIMARY KEY,
                position INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS details (
                id INTEGER PRIMARY KEY, meta TEXT, offer TEXT, checked INTEGER,
                override_title TEXT, manual_path TEXT
            );
            CREATE TABLE IF NOT EXISTS match_memory (
                id INTEGER PRIMARY KEY, path TEXT NOT NULL, stamp TEXT NOT NULL,
                track TEXT, digest TEXT
            );
            CREATE TABLE IF NOT EXISTS rejected_matches (
                id INTEGER NOT NULL, stamp TEXT NOT NULL, PRIMARY KEY(id,stamp)
            );
            CREATE TABLE IF NOT EXISTS inventory (
                path TEXT PRIMARY KEY, stamp TEXT NOT NULL, info TEXT NOT NULL,
                decision TEXT NOT NULL, error TEXT, active INTEGER DEFAULT 1
            );
            CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY,value TEXT);
            CREATE TABLE IF NOT EXISTS exclusions (
                key TEXT PRIMARY KEY, excluded INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS shortlist (
                url TEXT PRIMARY KEY, label TEXT NOT NULL, added INTEGER DEFAULT (unixepoch())
            );
            CREATE TABLE IF NOT EXISTS batch (
                id INTEGER PRIMARY KEY, signature TEXT NOT NULL, pick TEXT NOT NULL,
                state TEXT NOT NULL, note TEXT NOT NULL DEFAULT '', updated INTEGER DEFAULT (unixepoch())
            );
            CREATE TABLE IF NOT EXISTS releases (
                url TEXT PRIMARY KEY, info TEXT NOT NULL, checked INTEGER DEFAULT (unixepoch())
            );
            CREATE TABLE IF NOT EXISTS copied (
                source TEXT PRIMARY KEY, stamp TEXT, destination TEXT
            );
            CREATE TABLE IF NOT EXISTS pending_zip_cleanup (
                source TEXT PRIMARY KEY, stamp TEXT NOT NULL, files TEXT NOT NULL
            );",
        )?;
        Ok(Self(db))
    }

    pub fn known_likes(&self) -> Result<HashSet<String>> {
        let mut stmt = self
            .0
            .prepare("SELECT soundcloud_id FROM inbox WHERE soundcloud_id IS NOT NULL")?;
        Ok(stmt
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    // Callers submit newest first. Later discoveries appear above older batches.
    pub fn save(&mut self, links: &[Link]) -> Result<usize> {
        let tx = self.0.transaction()?;
        let mut added = 0;
        for link in links.iter().rev() {
            let values = params![link.url, link.title, link.soundcloud_id];
            let updated = tx
                .execute(
                    "UPDATE inbox SET
                    shared = shared OR ?3 IS NULL,
                    soundcloud_id = coalesce(?3, soundcloud_id),
                    title = CASE WHEN ?3 IS NULL THEN title ELSE ?2 END,
                    url = ?1
                 WHERE url = ?1 OR soundcloud_id = ?3",
                    values,
                )
                .context("could not reconcile link and SoundCloud ID")?;
            if updated == 0 {
                added += tx.execute(
                    "INSERT INTO inbox(url,title,soundcloud_id,shared) VALUES (?1,?2,?3,?3 IS NULL)", values
                )?;
            }
            if let Some(meta) = &link.meta {
                tx.execute(
                    "INSERT INTO details(id, meta) VALUES ((SELECT id FROM inbox WHERE url=?1),?2)
                  ON CONFLICT(id) DO UPDATE SET meta=excluded.meta,checked=NULL,offer=NULL WHERE meta IS NOT excluded.meta",
                    params![link.url, serde_json::to_string(meta)?],
                )?;
            }
        }
        // A backfill discovers older likes last. Reorder just the returned likes
        // within their existing display slots, keeping shared links and IDs intact.
        let mut seen = HashSet::new();
        let mut ids = vec![];
        let mut positions = vec![];
        for id in links.iter().filter_map(|l| l.soundcloud_id.as_deref()) {
            if seen.insert(id) {
                let pos: i64 = tx.query_row(
                    "SELECT coalesce(position,id) FROM inbox LEFT JOIN like_order USING(soundcloud_id)
                     WHERE soundcloud_id=?1", [id], |r| r.get(0))?;
                ids.push(id);
                positions.push(pos);
            }
        }
        positions.sort_unstable_by(|a, b| b.cmp(a));
        for (id, position) in ids.into_iter().zip(positions) {
            tx.execute(
                "INSERT OR REPLACE INTO like_order VALUES (?1,?2)",
                params![id, position],
            )?;
        }
        tx.commit()?;
        Ok(added)
    }

    pub fn items(&self) -> Result<Vec<Item>> {
        let mut stmt = self.0.prepare(
            "SELECT id,title,url,soundcloud_id IS NOT NULL,shared FROM inbox
             LEFT JOIN like_order USING(soundcloud_id) ORDER BY coalesce(position,id) DESC",
        )?;
        Ok(stmt
            .query_map([], |row| {
                Ok(Item {
                    id: row.get(0)?,
                    title: row.get(1)?,
                    url: row.get(2)?,
                    liked: row.get(3)?,
                    shared: row.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }
}
