use crate::inbox::{Inbox, Link};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::{collections::HashSet, fs, path::Path, process::Command};
use url::Url;

pub const BATCH: usize = 50;

#[derive(Deserialize)]
struct Entry {
    id: String,
    title: String,
    url: String,
}

pub fn plain(value: &str) -> String {
    value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn parse_likes(data: &[u8]) -> Result<Vec<Link>> {
    std::str::from_utf8(data)?
        .lines()
        .map(|line| {
            let entry: Entry = serde_json::from_str(line).context("invalid yt-dlp entry")?;
            let mut link = Link::parse(&entry.url)?;
            let url = Url::parse(&link.url)?;
            ensure!(
                url.host_str() == Some("soundcloud.com") && !entry.id.is_empty(),
                "invalid SoundCloud result"
            );
            let kind = if url.path_segments().and_then(|mut s| s.nth(1)) == Some("sets") {
                "set"
            } else {
                "track"
            };
            link.soundcloud_id = Some(format!("{kind}:{}", entry.id));
            link.title = plain(&entry.title);
            Ok(link)
        })
        .collect()
}

fn fetch(profile: &str, end: Option<usize>) -> Result<Vec<Link>> {
    let pages = tempfile::tempdir()?;
    let mut cmd = Command::new("yt-dlp");
    cmd.current_dir(pages.path()).arg("--write-pages");
    cmd.args([
        "--ignore-config",
        "--no-cache-dir",
        "--flat-playlist",
        "--skip-download",
        "--dump-json",
        "--socket-timeout",
        "10",
        "--retries",
        "1",
    ]);
    if let Some(n) = end {
        cmd.arg("--playlist-end").arg(n.to_string());
    }
    let out = cmd
        .arg(format!("https://soundcloud.com/{profile}/likes"))
        .output()
        .context("cannot run yt-dlp. Is it on PATH?")?;
    ensure!(
        out.status.success(),
        "{}",
        plain(
            String::from_utf8_lossy(&out.stderr)
                .lines()
                .last()
                .unwrap_or("yt-dlp failed")
        )
    );
    let mut links = parse_likes(&out.stdout)?;
    crate::discovery::attach_pages(pages.path(), &mut links)?;
    Ok(links)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LikeMode {
    Recent,
    Older,
    Latest(usize),
    All,
}

pub struct LikeReport {
    pub saved: usize,
    pub added: usize,
    pub checked: usize,
    pub exhausted: bool,
}

impl LikeReport {
    pub fn summary(&self) -> String {
        format!(
            "{} saved · {} checked · {} new",
            self.saved, self.checked, self.added
        )
    }
}

pub fn sync_likes(db: &mut Inbox, profile: &str, mode: LikeMode) -> Result<LikeReport> {
    let known = db.known_likes()?;
    let needs_meta = mode == LikeMode::Recent
        && db.0.query_row(
            "SELECT EXISTS(SELECT 1 FROM inbox LEFT JOIN details USING(id)
         WHERE soundcloud_id IS NOT NULL AND meta IS NULL)",
            [],
            |r| r.get::<_, bool>(0),
        )?;
    let minimum = if needs_meta { known.len() } else { 0 };
    let (links, exhausted) = collect_likes(&known, mode, minimum, |end| fetch(profile, end))?;
    db.save(&links)?;
    let saved = db.known_likes()?.len();
    Ok(LikeReport {
        saved,
        added: saved.saturating_sub(known.len()),
        checked: links.len(),
        exhausted,
    })
}

// Read a complete newest-first prefix so changes to the live list between
// requests can't shift offsets or put a backfilled page above newer likes.
fn collect_likes(
    known: &HashSet<String>,
    mode: LikeMode,
    minimum: usize,
    mut read: impl FnMut(Option<usize>) -> Result<Vec<Link>>,
) -> Result<(Vec<Link>, bool)> {
    let mut end = match mode {
        LikeMode::All => return Ok((read(None)?, true)),
        LikeMode::Latest(n) => {
            let links = read(Some(n))?;
            let exhausted = links.len() < n;
            return Ok((links, exhausted));
        }
        LikeMode::Recent => BATCH.max(minimum),
        LikeMode::Older => known
            .len()
            .checked_add(BATCH + 1)
            .context("too many likes")?,
    };
    loop {
        let mut batch = read(Some(end))?;
        let exhausted = batch.len() < end;
        if mode == LikeMode::Older {
            // Count unique unsaved IDs, not offsets. A removed like or a
            // repeated result shouldn't consume one of the 50 slots.
            let mut unseen = HashSet::new();
            if let Some(extra) = batch.iter().position(|link| {
                link.soundcloud_id.as_ref().is_some_and(|id| {
                    !known.contains(id) && unseen.insert(id) && unseen.len() > BATCH
                })
            }) {
                batch.truncate(extra);
                return Ok((batch, false));
            }
        } else if known.is_empty()
            || batch.iter().any(|link| {
                link.soundcloud_id
                    .as_ref()
                    .is_some_and(|id| known.contains(id))
            })
        {
            return Ok((batch, exhausted));
        }
        if exhausted {
            return Ok((batch, true));
        }
        end = end.checked_mul(2).context("too many likes")?;
    }
}

pub fn shortcuts(dir: &Path) -> Result<(Vec<Link>, Vec<String>)> {
    if !dir.try_exists()? {
        return Ok((vec![], vec![]));
    }
    let mut files = vec![];
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_file()
            && path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("txt"))
        {
            files.push((entry.metadata()?.modified()?, path));
        }
    }
    files.sort_unstable();
    let mut links = vec![];
    let mut issues = vec![];
    for (_, path) in files.into_iter().rev() {
        match fs::read_to_string(&path)
            .context("unable to read file")
            .and_then(|raw| {
                ensure!(raw.split_whitespace().count() == 1, "expected one URL");
                Link::parse(&raw)
            }) {
            Ok(link) => links.push(link),
            Err(err) => issues.push(format!("{}: {err}", plain(&path.display().to_string()))),
        }
    }
    Ok((links, issues))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    #[test]
    fn first_sync_then_find_overlap_then_backfill() -> Result<()> {
        let mut calls = Vec::new();
        let mut read = |end: Option<usize>| -> Result<Vec<Link>> {
            calls.push(end);
            Ok((0..end.unwrap_or(125))
                .map(|n| Link {
                    meta: None,
                    url: format!("https://soundcloud.com/a/{n}"),
                    soundcloud_id: Some(format!("track:{n}")),
                    title: n.to_string(),
                })
                .collect())
        };
        let first = collect_likes(&HashSet::new(), LikeMode::Recent, 0, &mut read)?.0;
        assert_eq!(first.len(), 50);
        let known = HashSet::from(["track:67".to_string()]);
        assert_eq!(
            collect_likes(&known, LikeMode::Recent, 0, &mut read)?
                .0
                .len(),
            100
        );
        assert_eq!(
            collect_likes(&known, LikeMode::All, 0, &mut read)?.0.len(),
            125
        );
        assert_eq!(
            collect_likes(&known, LikeMode::Latest(100), 0, &mut read)?
                .0
                .len(),
            100
        );
        assert_eq!(
            collect_likes(&known, LikeMode::Latest(10), 0, &mut read)?
                .0
                .len(),
            10
        );
        assert_eq!(
            calls,
            [Some(50), Some(50), Some(100), None, Some(100), Some(10)]
        );
        Ok(())
    }

    #[test]
    fn older_likes_page_by_unsaved_id_and_stop_at_the_end() -> Result<()> {
        let mut db = Inbox::init(Connection::open_in_memory()?)?;
        let read = |end: Option<usize>| -> Result<Vec<Link>> {
            // The saved like 0 disappeared, 51 appeared twice and 1 is new.
            std::iter::once(51)
                .chain(1..=120)
                .take(end.unwrap())
                .map(|n| {
                    let mut link = Link::parse(&format!("https://soundcloud.com/a/{n}"))?;
                    link.soundcloud_id = Some(format!("track:{n}"));
                    link.title = n.to_string();
                    Ok(link)
                })
                .collect()
        };
        let mut known: HashSet<_> = std::iter::once(0)
            .chain(2..=50)
            .map(|n| format!("track:{n}"))
            .collect();
        let (page, exhausted) = collect_likes(&known, LikeMode::Older, 0, read)?;
        assert!(!exhausted);
        assert_eq!(page.last().unwrap().title, "99");
        db.save(&page)?;
        known.extend(db.known_likes()?);
        assert_eq!(known.len(), 100);

        let (page, exhausted) = collect_likes(&known, LikeMode::Older, 0, read)?;
        assert!(exhausted);
        assert_eq!(db.save(&page)?, 21);
        let items = db.items()?;
        assert_eq!(items[0].title, "51");
        assert_eq!(items.last().unwrap().title, "120");
        let (again, exhausted) = collect_likes(&db.known_likes()?, LikeMode::Older, 0, read)?;
        assert!(exhausted);
        assert_eq!(db.save(&again)?, 0);
        Ok(())
    }

    #[test]
    fn backfill_keeps_newest_first() -> Result<()> {
        let mut db = Inbox::init(Connection::open_in_memory()?)?;
        let likes = parse_likes(
            br#"{"id":"42","title":"New","url":"https://soundcloud.com/a/b"}
{"id":"41","title":"Older","url":"https://soundcloud.com/a/c"}"#,
        )?;
        db.save(&likes[..1])?;
        assert_eq!(db.save(&likes)?, 1);
        assert_eq!(db.save(&likes)?, 0);
        db.save(&likes[..1])?;
        let items = db.items()?;
        assert_eq!(items[0].title, "New");
        assert_eq!(items.len(), 2);
        assert_eq!(items[1].title, "Older");
        Ok(())
    }

    #[test]
    fn shortcut_and_like_merge_across_restarts() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("inbox.sqlite");
        fs::write(
            dir.path().join("a.txt"),
            "https://soundcloud.com/a/b?si=123&utm_source=share\n",
        )?;
        fs::write(dir.path().join("b.txt"), "https://soundcloud.com/a/b")?;
        fs::write(dir.path().join("bad.txt"), "file:///tmp/private")?;
        let (links, issues) = shortcuts(dir.path())?;
        assert_eq!(links.len(), 2);
        assert_eq!(issues.len(), 1);
        let mut db = Inbox::init(Connection::open(&path)?)?;
        assert_eq!(db.save(&links)?, 1);
        drop(db);
        let mut db = Inbox::init(Connection::open(&path)?)?;
        let likes =
            parse_likes(br#"{"id":"42","title":"Test","url":"https://soundcloud.com/a/b"}"#)?;
        assert_eq!(db.save(&likes)?, 0);
        assert_eq!(db.save(&links)?, 0);
        assert_eq!(db.items()?.len(), 1);
        let item = db.items()?.remove(0);
        assert_eq!(item.source(), "Both");
        assert_eq!(item.title, "Test");
        Ok(())
    }

    #[test]
    fn distinct_apple_tracks_on_same_album() -> Result<()> {
        let mut db = Inbox::init(Connection::open_in_memory()?)?;
        let entries = [
            Link::parse("https://music.apple.com/a?i=1")?,
            Link::parse("https://music.apple.com/a?i=2")?,
        ];
        assert_eq!(db.save(&entries)?, 2);
        assert_eq!(db.items()?[0].url, entries[0].url);
        Ok(())
    }

    #[test]
    fn malformed_batch_fails_before_import() {
        assert!(parse_likes(b"{}").is_err());
        assert!(Link::parse("javascript:alert(1)").is_err());
        assert!(Link::parse("https://password@example.com").is_err());
    }

    #[test]
    fn renamed_track_and_playlist_do_not_collide() -> Result<()> {
        let mut db = Inbox::init(Connection::open_in_memory()?)?;
        let batch = parse_likes(
            br#"{"id":"42","title":"Song","url":"https://soundcloud.com/a/b"}
{"id":"42","title":"Set","url":"https://soundcloud.com/a/sets/b"}"#,
        )?;
        assert_eq!(db.save(&batch)?, 2);
        let update =
            parse_likes(br#"{"id":"42","title":"Changed","url":"https://soundcloud.com/a/c"}"#)?;
        assert_eq!(db.save(&update)?, 0);
        assert_eq!(db.items()?[0].title, "Changed");
        Ok(())
    }
}
