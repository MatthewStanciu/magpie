use crate::{
    catalog,
    discovery::{self, Offer},
    downloads::Downloads,
    inbox::Inbox,
    queue::{self, Group},
    shop,
    sources::{self, LikeMode, LikeReport},
};
use anyhow::{Context, Result};
use rusqlite::{Connection, params};
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicI64, Ordering},
        mpsc::{self, Sender},
    },
    thread,
    time::Duration,
};

pub type Status = (usize, String);
fn say(tx: &Sender<Status>, channel: usize, s: impl AsRef<str>) {
    let _ = tx.send((channel, sources::plain(s.as_ref())));
}

fn ingest(db: &mut Inbox, dir: &Path) -> Result<usize> {
    let (links, issues) = sources::shortcuts(dir)?;
    let n = db.save(&links)?;
    if let Some(issue) = issues.first() {
        anyhow::bail!("Shortcuts: {issue}")
    }
    Ok(n)
}

fn open(path: &Path) -> Result<Inbox> {
    Inbox::init(Connection::open(path)?)
}

// Keep paging independent of offer lookups. At most one likes request
// can be in flight, even if the user holds down the key.
pub struct LikeLoader {
    path: PathBuf,
    profile: &'static str,
    job: Option<thread::JoinHandle<Result<LikeReport>>>,
    next: Option<LikeMode>,
    pub label: String,
}

impl LikeLoader {
    fn start(path: &Path) -> Option<Self> {
        let profile = crate::config::get().soundcloud.as_deref()?;
        let mut loader = Self {
            path: path.to_owned(),
            profile,
            job: None,
            next: Some(LikeMode::Recent),
            label: String::new(),
        };
        loader.load();
        Some(loader)
    }

    pub fn load(&mut self) {
        let Some(mode) = self.next else { return };
        if self.job.is_some() {
            return;
        }
        let (path, profile) = (self.path.clone(), self.profile);
        self.label = if mode == LikeMode::Recent {
            "Checking recent likes…".into()
        } else {
            "Loading older likes…".into()
        };
        self.job = Some(thread::spawn(move || {
            sources::sync_likes(&mut open(&path)?, profile, mode)
        }));
    }

    pub fn poll(&mut self) {
        if !self
            .job
            .as_ref()
            .is_some_and(thread::JoinHandle::is_finished)
        {
            return;
        }
        let result = self
            .job
            .take()
            .unwrap()
            .join()
            .unwrap_or_else(|_| Err(anyhow::anyhow!("Sync stopped")));
        self.label = match result {
            Ok(report) => {
                self.next = (!report.exhausted).then_some(LikeMode::Older);
                let action = if report.exhausted {
                    "End of public likes".into()
                } else {
                    format!("Shift+L load {} more", sources::BATCH)
                };
                format!("{} · {action}", report.summary())
            }
            Err(e) => format!("Shift+L retry · {}", sources::plain(&e.to_string())),
        };
    }
}

// An old flat Bandcamp album listing can have a title and no artist.
fn missing_credit(r: &queue::Request) -> bool {
    r.meta.as_ref().is_some_and(|m| m.artist.trim().is_empty())
        && crate::bandcamp::release_url(&r.item.url).is_some()
}

fn needs_metadata(r: &queue::Request, now: i64) -> bool {
    if r.custom.is_some() {
        return false;
    }
    if r.meta.is_none() {
        return r.checked <= now - 3600;
    }
    // Retry the old title-only cache immediately. Failed metadata attempts
    // have no query, so they use the regular one-hour retry interval.
    missing_credit(r)
        && (r.checked <= now - 3600 || r.offer.as_ref().is_some_and(|o| o.query.is_some()))
}

// Keep one search in flight. A selected or retried item gets the next turn.
fn next_lookup(db: &Inbox, priority: &AtomicI64) -> Result<Option<String>> {
    let now = chrono::Utc::now().timestamp();
    let rows = queue::snapshot(db)?;
    let mut outstanding = rows
        .iter()
        .filter(|r| r.group == Group::Need && r.hint.is_none())
        .filter_map(|r| r.request.as_ref())
        .collect::<Vec<_>>();
    let first = priority.swap(0, Ordering::Relaxed);
    outstanding.sort_by_key(|r| r.item.id != first);
    for &r in &outstanding {
        if first != 0 && r.item.id != first {
            continue;
        }
        if !needs_metadata(r, now) {
            continue;
        }
        if r.item.liked && r.item.url.contains("soundcloud.com/") {
            continue;
        }
        match discovery::shared(&r.item.url) {
            Ok(m) if !m.title.is_empty() => {
                db.0.execute("INSERT INTO details(id,meta) VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET meta=excluded.meta,checked=NULL,offer=NULL",
                    params![r.item.id,serde_json::to_string(&m)?])?;
            }
            _ => discovery::store_offer(
                db,
                r.item.id,
                &Offer {
                    url: None,
                    text: "Press e to enter artist and title".into(),
                    query: None,
                    ..Default::default()
                },
            )?,
        }
        return Ok(Some("Reading shared links".into()));
    }
    for r in outstanding {
        if fresh(r, now)
            || (r.custom.is_none() && ((r.meta.is_none() && !r.item.liked) || missing_credit(r)))
        {
            continue;
        }
        let label = shop::query(r);
        if queue::norm(&label).len() < 2 || r.title().starts_with("http") || label.contains("://") {
            discovery::store_offer(
                db,
                r.item.id,
                &Offer {
                    url: None,
                    text: "Press e to enter artist and title".into(),
                    query: Some(shop::query(r)),
                    ..Default::default()
                },
            )?;
            continue;
        }
        let offer = shop::search(r).unwrap_or_else(|e| Offer {
            warning: format!("{e}"),
            text: "Search failed · r to retry".into(),
            query: Some(label.clone()),
            ..Default::default()
        });
        if queue::requests(db)?
            .iter()
            .any(|x| x.item.id == r.item.id && shop::query(x) == label && x.checked == r.checked)
        {
            discovery::store_offer(db, r.item.id, &offer)?;
        }
        return Ok(Some(format!("Checked {label}")));
    }
    Ok(None)
}

fn fresh(r: &queue::Request, now: i64) -> bool {
    r.offer.as_ref().is_some_and(|o| {
        o.query.as_deref() == Some(&shop::query(r))
            && r.checked > now - if o.warning.is_empty() { 86400 } else { 900 }
    })
}

pub fn run(db: &Inbox, path: &Path, home: &Path, shortcuts: &Path, preview: bool) -> Result<()> {
    let dir = home.join("Library/Application Support/Magpie");
    std::fs::create_dir_all(&dir)?;
    let lock = std::fs::File::create(dir.join("session.lock"))?;
    lock.try_lock()
        .context("Another Magpie session is already active")?;
    let (tx, rx) = mpsc::channel();
    let (stop, stopped) = mpsc::channel::<()>();
    let done = Arc::new(AtomicBool::new(false));
    let worker = {
        let tx = tx.clone();
        let (path, home, shortcuts) = (path.to_owned(), home.to_owned(), shortcuts.to_owned());
        thread::spawn(move || -> Result<()> {
            let mut db = open(&path)?;
            let mut watch = catalog::Watch::default();
            let mut downloads = Downloads::default();
            let mut cart_dirty = true;
            loop {
                if let Err(e) = ingest(&mut db, &shortcuts) {
                    say(&tx, 2, e.to_string())
                }
                let before = db.0.total_changes();
                let status = watch.run(&mut db, &home, !preview);
                cart_dirty |= db.0.total_changes() != before;
                match status {
                    Ok(msg) => {
                        say(&tx, 0, msg);
                        if !preview {
                            if cart_dirty {
                                match crate::batch::refresh_cart(&db, &home) {
                                    Ok(()) => cart_dirty = false,
                                    Err(e) => say(&tx, 2, format!("Cart refresh failed · {e}")),
                                }
                            }
                            match crate::archive::cleanup(&home, &db) {
                                Ok(n) if n > 0 => {
                                    say(&tx, 2, format!("Moved {n} verified album ZIP(s) to Trash"))
                                }
                                Err(e) => say(&tx, 2, format!("ZIP cleanup · {e}")),
                                _ => {}
                            }
                            match downloads.check(&home, &db, &watch.linked) {
                                Ok(n) if n > 0 => {
                                    say(&tx, 2, format!("Added {n} tracks from Downloads"))
                                }
                                Err(e) => say(&tx, 2, format!("Downloads: {e:#}")),
                                _ => {}
                            }
                        }
                    }
                    Err(e) => say(&tx, 0, format!("Paused · {e:#}")),
                }
                if !matches!(
                    stopped.recv_timeout(Duration::from_secs(5)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ) {
                    break;
                }
            }
            Ok(())
        })
    };
    let priority = Arc::new(AtomicI64::new(0));
    let selected = priority.clone();
    let likes = LikeLoader::start(path);
    let net_done = done.clone();
    let path = path.to_owned();
    thread::spawn(move || {
        let result = (|| -> Result<()> {
            let db = open(&path)?;
            let mut idle = false;
            while !net_done.load(Ordering::Acquire) {
                if catalog::setting(&db, "baseline")?.is_none() {
                    thread::sleep(Duration::from_millis(500));
                    continue;
                }
                let msg = next_lookup(&db, &selected)?;
                let waiting = msg.is_none();
                if !waiting || !idle {
                    say(&tx, 1, msg.as_deref().unwrap_or("Offers up to date"));
                }
                idle = waiting;
                for _ in 0..if waiting { 24 } else { 4 } {
                    if net_done.load(Ordering::Acquire) || selected.load(Ordering::Relaxed) != 0 {
                        break;
                    }
                    thread::sleep(Duration::from_millis(250));
                }
            }
            Ok(())
        })();
        if let Err(e) = result {
            say(&tx, 1, format!("Lookup paused · {e:#}"))
        }
    });
    let result = crate::dashboard::run(db, home, preview, rx, &worker, &priority, likes);
    done.store(true, Ordering::Release);
    let _ = stop.send(());
    worker
        .join()
        .map_err(|_| anyhow::anyhow!("File watcher stopped"))??;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{discovery::Meta, inbox::Link};
    #[test]
    fn incomplete_bandcamp_metadata_retries_without_overriding_edits() -> Result<()> {
        let mut db = Inbox::init(Connection::open_in_memory()?)?;
        let mut link = Link::parse("https://kelbin.bandcamp.com/album/shortcircuit")?;
        link.meta = Some(Meta {
            title: "Shortcircuit".into(),
            count: 2,
            ..Default::default()
        });
        db.save(&[link])?;
        let mut r = queue::requests(&db)?.remove(0);
        let now = chrono::Utc::now().timestamp();
        r.checked = now;
        r.offer = Some(Offer {
            query: Some("Shortcircuit".into()),
            ..Default::default()
        });
        assert!(needs_metadata(&r, now));
        r.custom = Some("Manual query".into());
        assert!(!needs_metadata(&r, now));
        r.custom = None;
        r.offer = Some(Offer::default());
        assert!(!needs_metadata(&r, now));
        assert!(needs_metadata(&r, now + 3601));
        r.meta.as_mut().unwrap().artist = "Kelbin".into();
        assert!(!needs_metadata(&r, now + 3601));
        assert_eq!(shop::query(&r), "Kelbin Shortcircuit");
        Ok(())
    }
}
