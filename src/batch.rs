//! A proposal can change as searches finish. A saved or approved pick is pinned
//! to its exact source. No search result can approve work or clear a skip.
use crate::{
    acquire::{Job, Selection},
    bandcamp::{self, Release},
    inbox::Inbox,
    offers_ui::{Choice, choices},
    queue::{self, Group, Request},
    shop,
};
use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
};

pub type Prices = HashMap<String, Release>;

#[derive(Default, Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Pick {
    pub choice: Option<Choice>,
    pub track: Option<Choice>,
    pub amount: Option<u64>,
    pub currency: String,
}
impl Pick {
    pub fn new(choice: Choice) -> Self {
        Self {
            choice: Some(choice),
            ..Default::default()
        }
    }
    pub fn prefer_album(&mut self, prices: &Prices) {
        if let Some(url) = self.bc()
            && let Some(album) = prices.get(&url).and_then(|r| r.album.as_deref())
        {
            let mut choice =
                Pick::new(Choice::page("BC album", "Containing Bandcamp album", album));
            choice.track = self.choice.clone();
            *self = choice;
        }
    }
    pub fn key(&self) -> String {
        let Some(c) = &self.choice else {
            return String::new();
        };
        bandcamp::canonical(c.key()).unwrap_or_else(|| c.key().to_owned())
    }
    pub fn fetch(&self) -> Option<&Selection> {
        self.choice.as_ref()?.fetch.as_ref()
    }
    pub fn album(&self) -> Option<&crate::peer_album::Album> {
        self.fetch()?.album.as_ref()
    }
    // slskd can advertise a different bitrate for the same lossless file in
    // search and folder listings. Peer and path determine transfer identity.
    pub fn coverage(&self) -> HashSet<String> {
        let track_key = |target: &str| match crate::acquire::peer_file(target) {
            Some((user, path)) => format!("peer:{user}:{path}"),
            None => target.to_owned(),
        };
        if let Some(a) = self.album() {
            let mut keys = HashSet::from([format!("folder:{}", a.folder.to_lowercase())]);
            keys.extend(a.tracks.iter().map(|t| track_key(&t.target)));
            keys
        } else {
            HashSet::from([track_key(&self.key())])
        }
    }
    pub fn bc(&self) -> Option<String> {
        bandcamp::canonical(self.choice.as_ref()?.url.as_deref()?)
    }
    pub fn price(&self, prices: &Prices) -> Option<(String, u64)> {
        let r = prices.get(&self.bc()?)?;
        let min = r.cents?;
        let n = self.amount.unwrap_or_else(|| {
            if min == 0 && r.nyp {
                r.dollar
                    .unwrap_or(if r.currency == "USD" { 100 } else { 0 })
            } else {
                min
            }
        });
        if min == 0 && !r.nyp && n > 0 {
            return None;
        }
        if n < min || (self.amount.is_some() && self.currency != r.currency) {
            return None;
        }
        Some((r.currency.clone(), n))
    }
}

pub fn propose(req: &Request) -> (Pick, &'static str) {
    let options = choices(req);
    let Some(c) = options.first() else {
        return (Pick::default(), "review");
    };
    let state = if req.artist_link().is_some() && (c.url.is_some() || c.source == "Direct audio") {
        "pick"
    } else if let Some(hit) = req.offer.as_ref().and_then(|o| o.hits.first())
        && (hit.backend == "bandcamp" || hit.backend == "soulseek")
        && (hit.url == c.key() || hit.item_ref == c.key())
    {
        let seconds = req.meta.as_ref().map_or(0, |m| m.seconds);
        let exact = (queue::norm(&hit.name()) == queue::norm(&shop::query(req))
            && (req.credited_track().is_none()
                || (seconds > 0 && hit.duration_secs.is_some_and(|d| d > 0))))
            || (hit.backend == "bandcamp"
                && seconds > 0
                && hit.duration_secs.is_some_and(|s| s > 0)
                && queue::norm(&hit.title) == queue::norm(&req.title())
                && req.meta.as_ref().is_some_and(|m| {
                    let artist = queue::norm(m.artist.split(" (@").next().unwrap_or_default());
                    artist.len() >= 4 && queue::norm(&hit.artist).contains(&artist)
                }));
        let album = req.meta.as_ref().is_some_and(|m| m.count > 0);
        if exact
            && !hit.mismatch(seconds)
            && album == (hit.kind == "album")
            && (hit.backend == "bandcamp"
                || (seconds > 0 && hit.duration_secs.is_some_and(|d| d > 0)))
        {
            "pick"
        } else {
            "review"
        }
    } else {
        let fallback = options.into_iter().find(|o| o.fetch.is_some());
        return (
            Pick {
                choice: fallback,
                ..Default::default()
            },
            "review",
        );
    };
    (Pick::new(c.clone()), state)
}

#[derive(Clone)]
pub struct Entry {
    pub req: Request,
    pub pick: Pick,
    pub state: String,
    pub note: String,
}
pub(crate) fn signature(r: &Request) -> String {
    serde_json::json!([
        r.item.url,
        r.label(),
        r.manual,
        r.artist_link(),
        r.meta.as_ref().map(|m| (m.seconds, m.count))
    ])
    .to_string()
}
impl Entry {
    pub fn id(&self) -> i64 {
        self.req.item.id
    }
    pub fn save(&self, db: &Inbox) -> Result<()> {
        db.0.execute(
            "INSERT INTO batch(id,signature,pick,state,note) VALUES(?1,?2,?3,?4,?5)
            ON CONFLICT(id) DO UPDATE SET signature=excluded.signature,pick=excluded.pick,
            state=excluded.state,note=excluded.note,updated=CASE WHEN batch.state IN ('browser','opened') AND excluded.state='opened' THEN batch.updated ELSE unixepoch() END",
            params![
                self.id(),
                signature(&self.req),
                serde_json::to_string(&self.pick)?,
                self.state,
                self.note
            ],
        )?;
        Ok(())
    }
    pub fn set(&mut self, db: &Inbox, state: &str, note: &str) -> Result<()> {
        self.state = state.into();
        self.note = note.into();
        self.save(db)
    }
    pub fn locked(&self) -> bool {
        matches!(self.state.as_str(), "running" | "queued" | "saved")
    }
    pub fn page(&self) -> bool {
        matches!(self.state.as_str(), "browser" | "opened")
    }
    pub fn change(&mut self, db: &Inbox, pick: Pick) -> Result<()> {
        ensure!(
            !self.locked(),
            "Press Space to stop the download before changing source"
        );
        self.pick = pick;
        if self.state == "skip" {
            self.set(db, "skip", "Manual only · Space to enable")
        } else {
            self.set(db, "pick", "")
        }
    }
    pub fn skip(&mut self, db: &Inbox) -> Result<()> {
        ensure!(self.state != "saved", "Already saved · awaiting inventory");
        self.set(
            db,
            "skip",
            "Manual only · Space to enable · manual purchases still match",
        )
    }
    pub fn toggle(&mut self, db: &Inbox) -> Result<()> {
        ensure!(self.state != "saved", "Already saved · awaiting inventory");
        if self.state == "skip" || self.state == "review" || self.state == "failed" {
            ensure!(self.pick.choice.is_some(), "Enter to choose a source");
            self.set(db, "pick", "")
        } else {
            self.skip(db)
        }
    }
}

pub fn entries(db: &Inbox) -> Result<Vec<Entry>> {
    Ok(entries_with_review(db)?.0)
}

pub fn entries_with_review(db: &Inbox) -> Result<(Vec<Entry>, usize)> {
    let mut review = 0;
    let mut stmt =
        db.0.prepare("SELECT signature,pick,state,note FROM batch WHERE id=?1")?;
    let mut entries = Vec::new();
    let cached = prices(db)?;
    for row in queue::snapshot(db)?
        .into_iter()
        .filter(|r| r.group == Group::Need)
    {
        let Some(req) = row.request else { continue };
        let saved = stmt
            .query_row([req.item.id], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .optional()?;
        // Keep submitted jobs visible, but resolve local matches before new bulk picks.
        if row.hint.is_some()
            && !saved.as_ref().is_some_and(|x| {
                matches!(x.2.as_str(), "queued" | "running" | "browser" | "opened")
            })
        {
            review += 1;
            continue;
        }
        let (mut pick, state, note) = match saved {
            Some((sig, json, state, note))
                if sig == signature(&req) || matches!(state.as_str(), "queued" | "running") =>
            {
                let mut saved: Pick = serde_json::from_str(&json)?;
                if matches!(state.as_str(), "pick" | "review" | "failed" | "skip")
                    && let Some(s) = saved.choice.as_mut().and_then(|c| c.fetch.as_mut())
                {
                    s.refresh_backups(&req);
                }
                // Older versions pinned search actions like real releases.
                // Never turn such a pin into an approved transfer.
                if saved.choice.as_ref().is_some_and(Choice::is_search) {
                    let (mut p, _) = propose(&req);
                    p.prefer_album(&cached);
                    if state == "skip" {
                        (p, state, note)
                    } else {
                        (p, "review".into(), "Previous search cleared · review this source and press Space to include".into())
                    }
                } else {
                    (saved, state, note)
                }
            }
            Some((_, _, state, _)) if state == "skip" => (
                propose(&req).0,
                state,
                "Manual only · Space to restore".into(),
            ),
            Some(_) => (
                propose(&req).0,
                "review".into(),
                "Discovery changed · check the source".into(),
            ),
            None => {
                let (mut p, s) = propose(&req);
                p.prefer_album(&cached);
                (p, s.into(), String::new())
            }
        };
        if state == "skip" && pick.choice.is_none() {
            pick = propose(&req).0;
        }
        if pick.track.is_none()
            && let Some(album) = pick.bc().filter(|u| u.contains("/album/"))
            && let Some(release) = cached.get(&album)
            && req.meta.as_ref().is_none_or(|m| m.count == 0)
        {
            let title = queue::norm(&req.title());
            let matches = release
                .singles
                .iter()
                .filter(|(t, _)| {
                    queue::norm(t) == title || queue::norm(t) == queue::norm(&req.label())
                })
                .collect::<Vec<_>>();
            if let [(t, url)] = matches.as_slice() {
                pick.track = Some(Choice::page("BC track", t, url));
            } else if let Some(o) = &req.offer
                && let Some(h) = o.hits.iter().find(|h| {
                    h.backend == "bandcamp"
                        && h.kind == "track"
                        && release.tracks.contains(&h.url)
                        && !h.mismatch(req.meta.as_ref().map_or(0, |m| m.seconds))
                        && (queue::norm(&h.title) == title
                            || queue::norm(&h.title) == queue::norm(&req.label()))
                })
            {
                pick.track = Some(Choice::page("BC track", &h.title, &h.url));
            }
        }
        entries.push(Entry {
            req,
            pick,
            state,
            note,
        });
    }
    Ok((entries, review))
}

pub fn skipped(db: &Inbox, id: i64) -> Result<bool> {
    Ok(db.0.query_row(
        "SELECT EXISTS(SELECT 1 FROM batch WHERE id=?1 AND state='skip')",
        [id],
        |r| r.get(0),
    )?)
}
pub fn finish(db: &Inbox, id: i64, state: &str, note: &str) -> Result<()> {
    crate::inbox::retry_busy(|| {
        db.0.execute(
            "UPDATE batch SET state=?2,note=?3 WHERE id=?1 AND state IN ('running','queued')",
            params![id, state, note],
        )
    })?;
    Ok(())
}

// The cursor lives alongside the immutable approval. Re-approving a Pick
// serializes it afresh and starts with the user's preferred peer.
pub fn record_attempt(db: &Inbox, id: i64, attempt: usize) -> Result<()> {
    ensure!(
        crate::inbox::retry_busy(|| db.0.execute(
            "UPDATE batch SET state='running',pick=json_set(pick,'$.attempt',?2)
         WHERE id=?1 AND state IN ('running','queued')",
            params![id, attempt as i64]
        ))? == 1,
        "Approval revoked"
    );
    Ok(())
}

pub fn resume_pick(json: &str) -> Result<(Selection, usize)> {
    let p: Pick = serde_json::from_str(json)?;
    let mut selection = p.fetch().context("Missing fetch target")?.clone();
    let attempt = serde_json::from_str::<serde_json::Value>(json)?["attempt"]
        .as_u64()
        .unwrap_or(1)
        .max(1) as usize;
    ensure!(
        attempt <= selection.backups.len() + 1 && attempt <= 4,
        "Invalid transfer cursor"
    );
    if attempt > 1 {
        selection.target = selection.backups.drain(..attempt - 1).next_back().unwrap();
        ensure!(
            crate::acquire::peer_file(&selection.target).is_some(),
            "Invalid backup"
        );
    }
    Ok((selection, attempt))
}

pub fn next(
    db: &Inbox,
    home: &Path,
    peer: bool,
    command: crate::acquire::FetchCommand,
) -> Result<Option<Job>> {
    let next =
        db.0.query_row(
            "SELECT id,signature,pick FROM batch WHERE state='queued'
         AND (COALESCE(json_extract(pick,'$.choice.fetch.target'),'') LIKE 'soulseek:%')=?1
         ORDER BY json_extract(pick,'$.attempt') IS NULL,updated,id LIMIT 1",
            [peer],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    let Some((id, sig, json)) = next else {
        return Ok(None);
    };
    let start = || -> Result<Job> {
        let r = queue::requests(db)?
            .into_iter()
            .find(|r| r.item.id == id)
            .context("Discovery removed")?;
        ensure!(sig == signature(&r), "Discovery changed · review again");
        let (selection, attempt) = resume_pick(&json)?;
        record_attempt(db, id, attempt)?;
        let mut job = Job::launch(db, home, &r, selection, command)?;
        job.batch = true;
        job.attempt = attempt;
        Ok(job)
    };
    match start() {
        Ok(job) => Ok(Some(job)),
        Err(e) => {
            finish(db, id, "failed", &format!("{e:#}"))?;
            Err(e)
        }
    }
}

pub fn prices(db: &Inbox) -> Result<Prices> {
    let mut stmt =
        db.0.prepare("SELECT url,info FROM releases WHERE checked > unixepoch()-86400")?;
    let mut p = Prices::new();
    for r in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (url, json) = r?;
        p.insert(url, serde_json::from_str(&json)?);
    }
    Ok(p)
}
pub fn money(cur: &str, n: u64) -> String {
    format!("{cur} {}.{:02}", n / 100, n % 100)
}
pub fn price_label(p: &Pick, prices: &Prices) -> String {
    match p.price(prices) {
        Some((_, 0)) if prices.get(&p.key()).is_some_and(|r| r.nyp) => "NYP · p set".into(),
        Some((_, 0)) => "Free".into(),
        Some((cur, n)) => money(&cur, n),
        None if p.amount.is_some() => "Check price".into(),
        None if p.bc().is_some() => "?".into(),
        _ => String::new(),
    }
}

#[derive(Default)]
pub struct Plan {
    pub work: Vec<Entry>,
    pub covered: Vec<i64>,
    pub pages: usize,
    pub totals: BTreeMap<String, u64>,
    pub unknown: usize,
}
impl Plan {
    pub fn new(rows: &[Entry], prices: &Prices) -> Self {
        let mut plan = Self::default();
        let mut reserved = HashSet::new();
        let mut tracks = HashSet::new();
        // Reserve existing approvals and album contents before considering singles.
        let mut ordered = rows
            .iter()
            .filter(|r| r.page() || r.locked() || r.state == "pick")
            .collect::<Vec<_>>();
        ordered.sort_by_key(|e| {
            (
                e.state == "pick",
                e.pick.album().is_none() && !e.pick.key().contains("/album/"),
            )
        });
        for e in ordered {
            let key = e.pick.key();
            if key.is_empty() {
                continue;
            }
            let coverage = e.pick.coverage();
            let covered = tracks.contains(&key) || !reserved.is_disjoint(&coverage);
            if !covered {
                reserved.extend(coverage);
            }
            if let Some(r) = prices.get(&key) {
                tracks.extend(r.tracks.iter().cloned());
                if let Some(single) = e
                    .pick
                    .track
                    .as_ref()
                    .and_then(|t| bandcamp::canonical(t.key()))
                {
                    tracks.insert(single);
                }
            }
            if e.state != "pick" {
                continue;
            }
            if covered {
                plan.covered.push(e.id());
                continue;
            }
            if e.pick.fetch().is_none() {
                plan.pages += 1;
                if e.pick.bc().is_some() {
                    if let Some((cur, n)) = e.pick.price(prices) {
                        *plan.totals.entry(cur).or_default() += n
                    } else {
                        plan.unknown += 1
                    }
                }
            }
            plan.work.push(e.clone())
        }
        plan
    }
    pub fn summary(&self) -> String {
        format!(
            "{} fetch · {} pages to approve · {} overlaps",
            self.work.len() - self.pages,
            self.pages,
            self.covered.len()
        )
    }
    pub fn needs_fx(&self) -> bool {
        self.totals.iter().any(|(cur, n)| cur != "USD" && *n != 0)
    }
    pub fn usd_total(&self, rates: Option<&bandcamp::Rates>) -> String {
        if self.unknown > 0 && self.totals.is_empty() {
            return format!("Bandcamp total pending · {} unpriced", self.unknown);
        }
        let mut cents = 0.0;
        for (cur, &n) in &self.totals {
            if cur == "USD" || n == 0 {
                cents += n as f64;
                continue;
            }
            let Some(rates) = rates else {
                return "Bandcamp total · fetching USD rates…".into();
            };
            let Some(rate) = rates.per_usd(cur) else {
                return format!("Bandcamp USD total unavailable · missing {cur} rate");
            };
            cents += n as f64 / rate;
        }
        // Round once across all currencies, never per release.
        let cents = cents.round() as u64;
        let approx = if self.needs_fx() { "≈ " } else { "" };
        let value = format!("{approx}${}.{:02} USD", cents / 100, cents % 100);
        if self.unknown > 0 {
            format!("Bandcamp subtotal {value} · {} unpriced", self.unknown)
        } else {
            format!("Bandcamp total {value}")
        }
    }
    pub fn only_bandcamp(&mut self) {
        self.work.retain(|e| e.pick.bc().is_some());
        self.pages = self.work.len();
    }
    pub fn approve(&self, db: &Inbox, preview: bool) -> Result<()> {
        ensure!(!preview, "Preview · queue disabled");
        ensure!(!self.work.is_empty(), "No selections to approve");
        let tx = db.writer()?;
        let current = entries(db)?;
        let proposed = Plan::new(&current, &prices(db)?);
        ensure!(
            proposed.totals == self.totals && proposed.unknown == self.unknown,
            "Prices changed · review again"
        );
        for mut e in self.work.clone() {
            ensure!(
                proposed.work.iter().any(|n| n.id() == e.id()
                    && n.pick == e.pick
                    && signature(&n.req) == signature(&e.req)),
                "Plan changed · review again"
            );
            if e.pick.fetch().is_some() {
                e.set(db, "queued", "")?;
            } else {
                let url = e
                    .pick
                    .choice
                    .as_ref()
                    .and_then(|c| c.url.as_ref())
                    .context("Missing browser URL")?;
                tx.execute(
                    "INSERT OR IGNORE INTO shortlist(url,label) VALUES(?1,?2)",
                    params![url, e.req.label()],
                )?;
                e.set(db, "browser", "o open · n next browser page")?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}

pub fn reset_candidates(rows: &[Entry]) -> BTreeMap<i64, String> {
    rows.iter()
        .filter(|e| e.page())
        .filter_map(|e| Some((e.id(), e.pick.bc()?)))
        .collect()
}

fn default_db(db: &Inbox, home: &Path) -> bool {
    db.0.path().map(Path::new)
        == Some(
            home.join("Library/Application Support/Magpie/library.sqlite")
                .as_path(),
        )
}

/// Reset only approvals still in Wanted. Keep the stored pick (including
/// explicit amounts and the alternate track), bookmarks and other jobs intact.
pub fn reset_bandcamp(
    db: &Inbox,
    home: &Path,
    preview: bool,
    expected: Option<&BTreeMap<i64, String>>,
) -> Result<usize> {
    ensure!(!preview, "Preview only · reopen live to reset approvals");
    let tx = db.writer()?;
    let targets = reset_candidates(&entries(db)?);
    ensure!(
        expected.is_none_or(|before| before == &targets),
        "Bandcamp batch changed · review again"
    );
    for id in targets.keys() {
        let changed = tx.execute(
            "UPDATE batch SET state='pick', note='', updated=unixepoch()
             WHERE id=?1 AND state IN ('browser','opened')",
            [id],
        )?;
        ensure!(changed == 1, "Bandcamp batch changed · review again");
    }
    // A private/test database must never replace the live extension plan.
    // Fail before committing if the extension file cannot be cleared.
    if default_db(db, home) {
        export(db, home)?;
    }
    tx.commit()?;
    Ok(targets.len())
}

pub const CART_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/ops/magpie-cart");

/// Only remove resolved approvals from the published cart. A library scan
/// must never add a release or replace an approved price. Serialize this
/// read/modify/write with the UI's approval and reset transactions.
pub fn refresh_cart(db: &Inbox, home: &Path) -> Result<()> {
    let dir = Path::new(CART_DIR);
    if !default_db(db, home) || !dir.join("batch.json").try_exists()? {
        return Ok(());
    }
    prune_cart(db, dir)
}

fn prune_cart(db: &Inbox, dir: &Path) -> Result<()> {
    let tx = db.writer()?;
    let mut items: Vec<serde_json::Value> =
        serde_json::from_str(&std::fs::read_to_string(dir.join("batch.json"))?)?;
    let count = items.len();
    if count > 0 {
        let outstanding = entries(db)?
            .into_iter()
            .filter(Entry::page)
            .filter_map(|e| e.pick.bc())
            .collect::<HashSet<_>>();
        items.retain(|v| {
            v["url"]
                .as_str()
                .is_some_and(|url| outstanding.contains(url))
        });
        if count != items.len() {
            write_cart(dir, &serde_json::to_string(&items)?)?
        }
    }
    tx.commit()?;
    Ok(())
}

/// The unpacked extension can read its own private resource without access
/// to other files on the Mac, a web server, or clipboard permissions.
pub fn export(db: &Inbox, home: &Path) -> Result<usize> {
    ensure!(
        default_db(db, home),
        "Use the default database to send a cart to Arc"
    );
    let dir = Path::new(CART_DIR);
    ensure!(
        dir.join("manifest.json").is_file(),
        "Cart extension missing · use c to copy"
    );
    let rows = entries(db)?;
    let n = rows
        .iter()
        .filter(|e| e.page() && e.pick.bc().is_some())
        .count();
    let data = if n == 0 {
        "[]".into()
    } else {
        cart(&rows, &prices(db)?)?
    };
    write_cart(dir, &data)?;
    Ok(n)
}

fn write_cart(dir: &Path, data: &str) -> Result<()> {
    let dest = dir.join("batch.json");
    if std::fs::read_to_string(&dest).ok().as_deref() != Some(data) {
        use std::io::Write;
        let mut tmp = tempfile::Builder::new()
            .prefix(".magpie-")
            .tempfile_in(dir)?;
        tmp.write_all(data.as_bytes())?;
        tmp.as_file().sync_all()?;
        tmp.persist(dest)?;
    }
    Ok(())
}

pub fn cart(rows: &[Entry], prices: &Prices) -> Result<String> {
    let mut items = vec![];
    let mut seen = HashSet::new();
    for e in rows.iter().filter(|e| e.page()) {
        let Some(url) = e.pick.bc() else { continue };
        if !seen.insert(url.clone()) {
            continue;
        }
        let amount = e.pick.price(prices);
        items.push(serde_json::json!({"url":url,"title":prices.get(&url).map(|r|format!("{} — {}",r.artist,r.title)).unwrap_or_else(||e.req.label()),
            "currency":amount.as_ref().map(|v|&v.0),"cents":amount.as_ref().map(|v|v.1),
            "minimum":prices.get(&url).and_then(|v|v.cents)}));
    }
    ensure!(!items.is_empty(), "Approve Bandcamp pages with B first");
    Ok(serde_json::to_string(&items)?)
}

pub fn stage(db: &Inbox, items: &[String]) -> Result<String> {
    let tx = db.writer()?;
    let prices = prices(db)?;
    let rows = entries(db)?;
    let mut selected = vec![];
    for item in items {
        let (id, n) = item.split_once('=').context("Expected ID=amount")?;
        let id = id.parse::<i64>()?;
        let mut e = rows
            .iter()
            .find(|e| e.id() == id && !e.locked() && e.state != "skip")
            .context("Missing, manual or busy item")?
            .clone();
        if e.pick.bc().is_none() {
            let u = e
                .req
                .offer
                .as_ref()
                .and_then(|o| o.url.as_deref())
                .and_then(bandcamp::canonical)
                .context("No Bandcamp release")?;
            e.pick = Pick::new(Choice::page("Bandcamp", &e.req.label(), &u));
        }
        e.pick.prefer_album(&prices);
        let url = e.pick.key();
        let r = prices
            .get(&url)
            .context("Refresh prices with magpie cart first")?;
        let min = r.cents.context("No listed price")?;
        let price = bandcamp::amount(n).context("Expected a decimal price")?;
        ensure!(
            price == min || (min == 0 && r.nyp),
            "Price changed for {}",
            r.title
        );
        ensure!(
            !selected
                .iter()
                .any(|p: &Entry| p.id() == id || p.pick.key() == url),
            "Duplicate release"
        );
        e.pick.amount = Some(price);
        e.pick.currency = r.currency.clone();
        tx.execute(
            "INSERT OR IGNORE INTO shortlist(url,label) VALUES(?1,?2)",
            params![url, e.req.label()],
        )?;
        e.set(db, "browser", "Awaiting browser download")?;
        selected.push(e);
    }
    let result = cart(&selected, &prices)?;
    tx.commit()?;
    Ok(result)
}

// A standalone single may also be on an EP. Only consider another listing
// on the same artist storefront with matching credit, title and runtime.
pub fn lookup(url: &str, req: &Request) -> Result<Release> {
    let mut info = bandcamp::quote(url)?;
    if url.contains("/track/")
        && info.album.is_none()
        && let Some(offer) = &req.offer
    {
        let original = url::Url::parse(url)?;
        for hit in offer
            .hits
            .iter()
            .filter(|h| {
                h.backend == "bandcamp"
                    && h.kind == "track"
                    && queue::norm(&h.title) == queue::norm(&info.title)
                    && queue::norm(&h.artist) == queue::norm(&info.artist)
                    && h.duration_secs.is_some_and(|v| {
                        v > 0
                            && req
                                .meta
                                .as_ref()
                                .is_some_and(|m| m.seconds > 0 && m.seconds.abs_diff(v) <= 2)
                    })
                    && bandcamp::canonical(&h.url).as_deref() != Some(url)
                    && url::Url::parse(&h.url).is_ok_and(|u| u.origin() == original.origin())
            })
            .take(2)
        {
            if let Ok(other) = bandcamp::quote(&hit.url)
                && other.album.is_some()
            {
                info.album = other.album;
                break;
            }
        }
    }
    Ok(info)
}

/// Print a review list. This does not approve any request, including artist links.
pub fn inspect(db: &Inbox) -> Result<()> {
    for e in entries(db)?
        .into_iter()
        .filter(|e| !e.locked() && e.state != "skip")
    {
        let primary = e.pick.bc();
        let Some(url) = primary.clone().or_else(|| {
            e.req
                .offer
                .as_ref()?
                .url
                .as_deref()
                .and_then(bandcamp::canonical)
        }) else {
            continue;
        };
        let tag = if primary.is_none() {
            "alternate"
        } else {
            &e.state
        };
        let mut url = url;
        let info = match lookup(&url, &e.req) {
            Ok(mut release) => {
                if let Some(parent) = release.album.clone() {
                    db.0.execute(
                        "INSERT OR REPLACE INTO releases(url,info) VALUES(?1,?2)",
                        params![url, serde_json::to_string(&release)?],
                    )?;
                    url = parent;
                    release = bandcamp::quote(&url)?;
                }
                let result = format!(
                    "{} · {} · {} · {}",
                    release.artist,
                    release.title,
                    if release.count > 0 {
                        format!("{} tracks", release.count)
                    } else {
                        "single".into()
                    },
                    release
                        .cents
                        .map(|n| money(&release.currency, n))
                        .unwrap_or_else(|| "manual".into())
                );
                db.0.execute(
                    "INSERT OR REPLACE INTO releases(url,info) VALUES(?1,?2)",
                    params![url, serde_json::to_string(&release)?],
                )?;
                result
            }
            Err(e) => e.to_string(),
        };
        println!(
            "{}\t{}\t{}\t{}\t{}",
            e.id(),
            tag,
            crate::sources::plain(&e.req.label()),
            url,
            crate::sources::plain(&info)
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        discovery::{Meta, Offer, store_offer},
        inbox::Link,
        shop::Hit,
    };
    use rusqlite::Connection;
    const ALBUM: &str = "https://label.bandcamp.com/album/album";
    const SINGLE: &str = "https://label.bandcamp.com/track/single";

    #[test]
    fn usd_estimate_converts_currency_totals_and_rounds_once() {
        let rates = bandcamp::Rates::parse(
            "<Cube currency='USD' rate='1.0704'/><Cube currency='GBP' rate='0.83885'/><Cube currency='SEK' rate='11.3685'/>",
        );
        let mut p = Plan::default();
        p.totals.insert("USD".into(), 2079);
        p.totals.insert("JPY".into(), 0);
        assert_eq!(p.usd_total(None), "Bandcamp total $20.79 USD");
        p.totals.insert("GBP".into(), 1833);
        p.totals.insert("EUR".into(), 893);
        p.totals.insert("SEK".into(), 1057);
        assert!(p.usd_total(None).contains("fetching"));
        assert_eq!(p.usd_total(Some(&rates)), "Bandcamp total ≈ $54.73 USD");
        p.unknown = 1;
        assert_eq!(
            p.usd_total(Some(&rates)),
            "Bandcamp subtotal ≈ $54.73 USD · 1 unpriced"
        );
        p.totals.insert("JPY".into(), 100);
        assert!(p.usd_total(Some(&rates)).contains("unavailable"));
        p.totals.clear();
        assert!(!p.usd_total(None).contains('$'));
    }

    #[test]
    fn guest_credit_search_recovers_a_pinned_search_without_approval() -> Result<()> {
        use crate::{
            catalog::Local,
            queue::{Key, Query},
        };
        let mut db = Inbox::init(Connection::open_in_memory()?)?;
        let mut link = Link::parse("https://soundcloud.com/frostchildren/i-will-kill-you-6")?;
        link.meta = Some(Meta {
            title: "i will kill you. (w/ Olswel)".into(),
            artist: "Frost Children".into(),
            seconds: 168,
            ..Default::default()
        });
        db.save(&[link])?;
        let mut e = entries(&db)?.remove(0);
        let mut req = e.req.clone();
        assert_eq!(shop::query(&req), "Frost Children Olswel i will kill you");
        let search = choices(&req).into_iter().find(Choice::is_search).unwrap();
        assert_eq!(
            search.key(),
            "https://bandcamp.com/search?q=Frost+Children+Olswel+i+will+kill+you"
        );
        e.change(&db, Pick::new(search))?;
        let file = Local {
            artist: "Frost Children, Olswel".into(),
            title: "i will kill you.".into(),
            seconds: 168,
            ..Default::default()
        };
        let q = Query::new(&req);
        assert!(q.matches_download(&Key::new(&file)));
        assert!(!q.matches_download(&Key::new(&Local {
            seconds: 210,
            ..file.clone()
        })));
        assert!(!q.matches_download(&Key::new(&Local {
            artist: "Frost Children".into(),
            ..file.clone()
        })));
        let offer = Offer {
            hits: vec![Hit {
                backend: "bandcamp".into(),
                kind: "track".into(),
                title: file.title,
                artist: file.artist,
                duration_secs: Some(168),
                url: SINGLE.into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        store_offer(&db, e.id(), &offer)?;
        req.offer = Some(offer);
        assert_eq!(propose(&req).1, "pick");
        let track = Release {
            album: Some(ALBUM.into()),
            ..Default::default()
        };
        db.0.execute(
            "INSERT INTO releases(url,info) VALUES(?1,?2)",
            params![SINGLE, serde_json::to_string(&track)?],
        )?;
        let recovered = entries(&db)?.remove(0);
        assert_eq!(recovered.pick.key(), ALBUM);
        assert_eq!(recovered.state, "review");
        assert!(Plan::new(&[recovered], &prices(&db)?).work.is_empty());
        e.skip(&db)?;
        assert_eq!(entries(&db)?[0].state, "skip");
        req.meta.as_mut().unwrap().title = "Song (Club Mix) [feat. Guest]".into();
        assert_eq!(shop::query(&req), "Frost Children Guest Song (Club Mix)");
        req.custom = Some("My Title (w/ Guest)".into());
        assert_eq!(shop::query(&req), "My Title (w/ Guest)");
        Ok(())
    }

    fn fixture() -> Result<Inbox> {
        let mut db = Inbox::init(Connection::open_in_memory()?)?;
        let mut track = Link::parse("https://soundcloud.com/example/song")?;
        track.meta = Some(Meta {
            title: "Song".into(),
            artist: "Artist".into(),
            seconds: 123,
            ..Default::default()
        });
        db.save(&[Link::parse(ALBUM)?, Link::parse(SINGLE)?, track])?;
        let id = queue::requests(&db)?
            .into_iter()
            .find(|r| r.title() == "Song")
            .unwrap()
            .item
            .id;
        store_offer(
            &db,
            id,
            &Offer {
                hits: vec![Hit {
                    backend: "soulseek".into(),
                    item_ref: "soulseek:1:0:user:song.flac".into(),
                    formats: Some(vec!["FLAC".into()]),
                    artist: "Artist".into(),
                    title: "Song".into(),
                    duration_secs: Some(124),
                    kind: "track".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
        )?;
        let release = Release {
            tracks: vec![SINGLE.into()],
            currency: "USD".into(),
            cents: Some(250),
            ..Default::default()
        };
        db.0.execute(
            "INSERT INTO releases(url,info) VALUES(?1,?2)",
            params![ALBUM, serde_json::to_string(&release)?],
        )?;
        Ok(db)
    }
    #[test]
    fn filed_remix_removes_only_its_approved_page_from_extension() -> Result<()> {
        let mut db = Inbox::init(Connection::open_in_memory()?)?;
        let mut link = Link::parse("https://soundcloud.com/kavari/la")?;
        link.meta = Some(Meta {
            artist: "Boy Harsher".into(),
            uploader: "KAVARI".into(),
            title: "LA (KAVARI KETADRONE SLEEP MIX)".into(),
            seconds: 506,
            buy: Some(ALBUM.into()),
            ..Default::default()
        });
        db.save(&[link, Link::parse(SINGLE)?])?;
        for mut e in entries(&db)? {
            e.set(&db, "browser", "")?;
        }
        let dir = tempfile::tempdir()?;
        let keep = serde_json::json!({"url":SINGLE,"cents":555});
        let plan = serde_json::json!([{"url":ALBUM,"cents":100},keep]);
        write_cart(dir.path(), &plan.to_string())?;
        prune_cart(&db, dir.path())?;
        let read = || -> Result<serde_json::Value> {
            Ok(serde_json::from_slice(&std::fs::read(
                dir.path().join("batch.json"),
            )?)?)
        };
        assert_eq!(read()?, plan);
        let file = crate::catalog::Local {
            path: "/albums/32.flac".into(),
            artist: "KAVARI".into(),
            title: "BOY HARSHER - LA (KAVARI KETADRONE SLEEP MIX)".into(),
            seconds: 505,
            filed: true,
            ..Default::default()
        };
        db.0.execute("INSERT INTO inventory(path,stamp,info,decision) VALUES('/albums/32.flac','stamp',?1,'complete')",[serde_json::to_string(&file)?])?;
        assert!(
            queue::snapshot(&db)?
                .iter()
                .any(|row| row.request.is_some() && row.group == Group::Filed)
        );
        prune_cart(&db, dir.path())?;
        assert_eq!(read()?, serde_json::json!([keep]));
        db.0.execute("UPDATE inventory SET active=0", [])?;
        prune_cart(&db, dir.path())?;
        assert_eq!(read()?, serde_json::json!([keep]));
        Ok(())
    }
    #[test]
    fn album_by_default_bandcamp_only_and_reversible_toggle() -> Result<()> {
        let db = fixture()?;
        let t = Release {
            album: Some(ALBUM.into()),
            currency: "USD".into(),
            cents: Some(100),
            ..Default::default()
        };
        db.0.execute(
            "INSERT INTO releases(url,info) VALUES(?1,?2)",
            params![SINGLE, serde_json::to_string(&t)?],
        )?;
        let p = prices(&db)?;
        let mut rows = entries(&db)?;
        let e = rows.iter_mut().find(|e| e.req.item.url == SINGLE).unwrap();
        assert_eq!(e.pick.key(), ALBUM);
        assert_eq!(e.pick.price(&p), Some(("USD".into(), 250)));
        crate::batch_ui::switch_release(e, &db, &p)?;
        assert_eq!(e.pick.key(), SINGLE);
        assert_eq!(e.pick.price(&p), Some(("USD".into(), 100)));
        let mut rows = entries(&db)?;
        let e = rows.iter_mut().find(|e| e.req.item.url == SINGLE).unwrap();
        assert_eq!(e.pick.key(), SINGLE);
        crate::batch_ui::switch_release(e, &db, &p)?;
        assert_eq!(e.pick.key(), ALBUM);
        let mut plan = Plan::new(&entries(&db)?, &p);
        plan.only_bandcamp();
        assert_eq!(plan.work.len(), 1);
        plan.approve(&db, false)?;
        assert!(!entries(&db)?.iter().any(|e| e.locked()));
        Ok(())
    }
    #[test]
    fn preview_confirmation_overlap_and_cart() -> Result<()> {
        let db = fixture()?;
        let prices = prices(&db)?;
        let rows = entries(&db)?;
        let plan = Plan::new(&rows, &prices);
        assert_eq!((plan.work.len(), plan.pages, plan.covered.len()), (2, 1, 1));
        assert_eq!(plan.totals["USD"], 250);
        assert_eq!(plan.usd_total(None), "Bandcamp total $2.50 USD");
        assert!(plan.approve(&db, true).is_err());
        assert!(cart(&entries(&db)?, &prices).is_err());
        plan.approve(&db, false)?;
        assert!(plan.approve(&db, false).is_err());
        let rows = entries(&db)?;
        assert_eq!(rows.iter().filter(|r| r.state == "queued").count(), 1);
        assert!(Plan::new(&rows, &prices).work.is_empty());
        let data: serde_json::Value = serde_json::from_str(&cart(&rows, &prices)?)?;
        assert_eq!(data.as_array().unwrap().len(), 1);
        assert_eq!(data[0]["url"], ALBUM);
        assert_eq!(data[0]["cents"], 250);
        assert_eq!(
            db.0.query_row("SELECT count(*) FROM shortlist", [], |r| r.get::<_, i64>(0))?,
            1
        );
        Ok(())
    }
    #[test]
    fn reset_revokes_only_outstanding_bandcamp_approvals() -> Result<()> {
        let db = fixture()?;
        let home = tempfile::tempdir()?;
        let mut rows = entries(&db)?;
        let album = rows.iter_mut().find(|e| e.req.item.url == ALBUM).unwrap();
        album.pick.currency = "USD".into();
        album.pick.amount = Some(450);
        album.set(&db, "opened", "Waiting for download")?;
        let pick = album.pick.clone();
        let single = rows.iter_mut().find(|e| e.req.item.url == SINGLE).unwrap();
        single.set(&db, "browser", "Open page")?;
        let other = rows.iter_mut().find(|e| e.req.title() == "Song").unwrap();
        other.pick = Pick::new(Choice::page(
            "Artist link",
            "Song",
            "https://example.com/gate",
        ));
        other.set(&db, "browser", "Keep")?;
        let targets = reset_candidates(&rows);
        assert_eq!(targets.len(), 2);
        assert!(reset_bandcamp(&db, home.path(), true, None).is_err());
        assert!(reset_bandcamp(&db, home.path(), false, Some(&BTreeMap::new())).is_err());
        assert_eq!(reset_candidates(&entries(&db)?), targets);
        assert_eq!(reset_bandcamp(&db, home.path(), false, Some(&targets))?, 2);
        assert_eq!(reset_bandcamp(&db, home.path(), false, None)?, 0);
        let after = entries(&db)?;
        for e in &after {
            if targets.contains_key(&e.id()) {
                assert_eq!(e.state, "pick");
                assert!(e.note.is_empty());
            } else {
                assert_eq!(e.state, "browser");
                assert_eq!(e.note, "Keep");
            }
        }
        assert_eq!(
            after.iter().find(|e| e.req.item.url == ALBUM).unwrap().pick,
            pick
        );
        let p = prices(&db)?;
        assert!(cart(&after, &p).is_err());
        let mut plan = Plan::new(&after, &p);
        plan.only_bandcamp();
        assert_eq!(plan.totals["USD"], 450);
        plan.approve(&db, false)?;
        let data: serde_json::Value = serde_json::from_str(&cart(&entries(&db)?, &p)?)?;
        assert_eq!(data[0]["cents"], 450);
        Ok(())
    }
    #[test]
    fn reset_keeps_manual_skips_and_queued_fetches() -> Result<()> {
        let db = fixture()?;
        let home = tempfile::tempdir()?;
        let mut rows = entries(&db)?;
        rows.iter_mut()
            .find(|e| e.req.item.url == SINGLE)
            .unwrap()
            .skip(&db)?;
        Plan::new(&rows, &prices(&db)?).approve(&db, false)?;
        assert_eq!(reset_bandcamp(&db, home.path(), false, None)?, 1);
        let rows = entries(&db)?;
        assert!(
            rows.iter()
                .any(|e| e.state == "skip" && e.req.item.url == SINGLE)
        );
        assert!(
            rows.iter()
                .any(|e| e.state == "queued" && e.req.title() == "Song")
        );
        Ok(())
    }
    #[test]
    fn skip_revokes_current_plan_and_survives_edit_refresh_and_resume() -> Result<()> {
        let db = fixture()?;
        let mut rows = entries(&db)?;
        let prices = prices(&db)?;
        let plan = Plan::new(&rows, &prices);
        let e = rows.iter_mut().find(|e| e.pick.fetch().is_some()).unwrap();
        e.skip(&db)?;
        assert!(plan.approve(&db, false).is_err());
        assert!(entries(&db)?.iter().all(|r| !r.page()));
        let alt = choices(&e.req)
            .into_iter()
            .find(|c| c.source == "SC fallback")
            .unwrap();
        e.change(&db, Pick::new(alt))?;
        assert!(skipped(&db, e.id())?);
        queue::edit(&db, e.id(), "Better title")?;
        crate::transfers::Scheduler::new(&db, false)?;
        let mut latest = entries(&db)?;
        let item = latest.iter_mut().find(|r| r.id() == e.id()).unwrap();
        assert_eq!(item.state, "skip");
        item.toggle(&db)?;
        assert!(!skipped(&db, e.id())?);
        Ok(())
    }
    #[test]
    fn prevent_stale_queued_work_without_running_a_command() -> Result<()> {
        let db = fixture()?;
        let p = prices(&db)?;
        Plan::new(&entries(&db)?, &p).approve(&db, false)?;
        crate::transfers::Scheduler::new(&db, false)?;
        let mut rows = entries(&db)?;
        let song = rows.iter_mut().find(|e| e.pick.fetch().is_some()).unwrap();
        assert_eq!(song.state, "queued");
        let id = song.id();
        let peer = song.pick.key().starts_with("soulseek:");
        let home = tempfile::tempdir()?;
        let mut job = None;
        assert!(Job::tick(&mut job, &db, home.path(), true).is_none());
        queue::edit(&db, id, "New title")?;
        assert!(next(&db, home.path(), peer, |_, _| panic!("stale fetch")).is_err());
        assert!(!home.path().join("Library").exists());
        assert!(next(&db, home.path(), peer, |_, _| panic!("stale fetch"))?.is_none());
        Ok(())
    }
    #[test]
    fn direct_links_and_mismatches_require_the_right_route() -> Result<()> {
        let db = fixture()?;
        let mut r = entries(&db)?
            .into_iter()
            .find(|e| e.pick.fetch().is_some())
            .unwrap()
            .req;
        r.offer.as_mut().unwrap().hits[0].duration_secs = Some(240);
        assert_eq!(propose(&r).1, "review");
        for url in [
            "https://hypeddit.com/album",
            "https://127.0.0.1/music.wav",
            "https://example.org/download.zip",
            "http://example.org/file.mp3",
        ] {
            r.meta.as_mut().unwrap().buy = Some(url.into());
            assert!(propose(&r).0.fetch().is_none())
        }
        r.meta.as_mut().unwrap().buy = Some("https://artist.example.org/files/track.flac".into());
        assert!(propose(&r).0.fetch().is_some());
        Ok(())
    }
}
