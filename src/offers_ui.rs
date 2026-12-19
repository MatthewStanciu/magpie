use crate::{
    acquire::Selection,
    dashboard::open_link,
    discovery::web,
    inbox::Inbox,
    queue::{self, Request},
    shop::{self, domain, length},
    sources::plain,
    transfers::Scheduler,
};
use anyhow::{Context, Result, ensure};
use crossterm::event::{self, Event, KeyCode as Key, KeyEventKind, KeyModifiers};
use ratatui::{
    DefaultTerminal,
    prelude::*,
    widgets::{List, ListState, Paragraph, Wrap},
};
use rusqlite::params;
use std::{
    sync::atomic::{AtomicI64, Ordering},
    time::{Duration, Instant},
};

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, PartialEq)]
pub(crate) struct Choice {
    pub source: String,
    pub label: String,
    pub detail: String,
    pub url: Option<String>,
    pub fetch: Option<Selection>,
}
impl Choice {
    pub fn soulseek(&self) -> bool {
        self.fetch
            .as_ref()
            .is_some_and(|s| crate::acquire::peer_file(&s.target).is_some())
    }
    pub fn is_search(&self) -> bool {
        matches!(self.source.as_str(), "Bandcamp" | "Beatport" | "Amazon")
            && [
                "https://bandcamp.com/search?",
                "https://www.beatport.com/search?",
                "https://www.amazon.com/s?",
            ]
            .iter()
            .any(|prefix| self.key().starts_with(prefix))
    }
    pub fn page(source: &str, label: &str, raw: &str) -> Self {
        Self {
            source: source.into(),
            label: plain(label),
            detail: plain(raw),
            url: web(raw),
            fetch: None,
        }
    }
    pub fn key(&self) -> &str {
        self.url
            .as_deref()
            .or_else(|| self.fetch.as_ref().map(|s| s.target.as_str()))
            .unwrap_or_default()
    }
}

pub fn choices(r: &Request) -> Vec<Choice> {
    let mut list = Vec::new();
    let q = shop::query(r);
    let seconds = r.meta.as_ref().map_or(0, |m| m.seconds);
    if let Some(link) = r.artist_link() {
        if crate::acquire::direct_name(link).is_some() {
            list.push(Choice {
                source: "Direct audio".into(),
                label: plain(&r.label()),
                detail: plain(link),
                url: None,
                fetch: Some(Selection {
                    album: None,
                    backups: vec![],
                    target: link.into(),
                    format: String::new(),
                    duration: seconds,
                }),
            });
        }
        list.push(Choice::page(
            "Artist link",
            &format!(
                "{} · {}",
                r.label(),
                if domain(link, "hypeddit.com") {
                    "Hypeddit · complete gate in browser"
                } else {
                    link
                }
            ),
            link,
        ));
    }
    let mut fallback = vec![];
    if let Some(o) = &r.offer {
        for h in &o.hits {
            let warning = if h.mismatch(seconds) {
                "≠ length · "
            } else {
                ""
            };
            let label = format!("{warning}{}", h.details());
            if h.backend == "bandcamp" {
                if list.iter().any(|c| c.key() == h.url) {
                    continue;
                }
                let mut c = Choice::page(
                    if h.kind == "album" {
                        "BC album"
                    } else {
                        "BC track"
                    },
                    &label,
                    &h.url,
                );
                if let Some(formats) = &h.formats {
                    let preferred = shop::PREFERRED_FORMATS
                        .into_iter()
                        .filter(|f| formats.iter().any(|s| s == f))
                        .collect::<Vec<_>>();
                    if !preferred.is_empty() {
                        c.detail = format!("{} · {}", c.detail, preferred.join(" / "));
                    }
                }
                list.push(c);
            } else if h.backend == "soulseek" || (h.backend == "soundcloud" && !shop::direct_sc(r))
            {
                let slsk = h.backend == "soulseek";
                let mut c = Choice {
                    source: if slsk {
                        format!("Slsk {}", h.format())
                    } else {
                        "SC fallback".into()
                    },
                    label,
                    detail: plain(&h.url),
                    url: None,
                    fetch: Some(Selection {
                        album: None,
                        backups: vec![],
                        target: h.item_ref.clone(),
                        format: if slsk {
                            h.format().into()
                        } else {
                            String::new()
                        },
                        duration: h.duration_secs.unwrap_or_default(),
                    }),
                };
                if slsk {
                    if let Some(s) = &mut c.fetch {
                        s.refresh_backups(r)
                    }
                    list.push(c)
                } else {
                    fallback.push(c)
                }
            }
        }
    }
    if !q.is_empty() && !q.contains("://") {
        for (name, base, param) in [
            ("Bandcamp", "https://bandcamp.com/search", "q"),
            ("Beatport", "https://www.beatport.com/search", "q"),
            ("Amazon", "https://www.amazon.com/s?i=digital-music", "k"),
        ] {
            list.push(Choice::page(
                name,
                &format!("Search in browser for {q}"),
                &shop::store_search(base, param, &q),
            ));
        }
    }
    if shop::direct_sc(r) {
        list.push(Choice {
            source: "SC fallback".into(),
            label: "Fetch original SoundCloud link · may be lossy".into(),
            detail: plain(&r.item.url),
            url: None,
            fetch: Some(Selection {
                album: None,
                backups: vec![],
                target: r.item.url.clone(),
                format: String::new(),
                duration: seconds,
            }),
        });
    }
    list.extend(fallback);
    list.push(Choice::page(
        "Source",
        "Open original discovery",
        &r.item.url,
    ));
    list
}

fn saved(db: &Inbox) -> Result<Vec<Choice>> {
    let mut stmt =
        db.0.prepare("SELECT label,url FROM shortlist ORDER BY added DESC,rowid DESC")?;
    Ok(stmt
        .query_map([], |r| {
            Ok(Choice::page(
                "Saved",
                &r.get::<_, String>(0)?,
                &r.get::<_, String>(1)?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?)
}

fn toggle(db: &Inbox, c: &Choice) -> Result<bool> {
    let url = c.url.as_ref().context("Only browser links can be saved")?;
    if db.0.execute("DELETE FROM shortlist WHERE url=?1", [url])? != 0 {
        return Ok(false);
    }
    db.0.execute(
        "INSERT INTO shortlist(url,label) VALUES(?1,?2)",
        params![url, c.label],
    )?;
    Ok(true)
}

pub enum AlbumAction {
    Preview,
    Select,
    Fetch,
}

// Keep advancing existing jobs while waiting for the peer and during review.
pub fn review_album(
    term: &mut DefaultTerminal,
    db: &Inbox,
    home: &std::path::Path,
    job: &mut Scheduler,
    track: &Choice,
    action: AlbumAction,
) -> Result<Option<Choice>> {
    let single = track.clone();
    let mut worker = Some(std::thread::spawn(move || {
        crate::peer_album::lookup(single)
    }));
    let mut album: Option<Choice> = None;
    let mut state = ListState::default();
    state.select_first();
    loop {
        job.tick(db, home);
        if worker.as_ref().is_some_and(|w| w.is_finished()) {
            let choice = worker
                .take()
                .unwrap()
                .join()
                .map_err(|_| anyhow::anyhow!("Album lookup stopped"))??;
            let listing = choice
                .fetch
                .as_ref()
                .and_then(|s| s.album.as_ref())
                .context("Missing album")?;
            state.select(listing.tracks.iter().position(|t| t.target == track.key()));
            album = Some(choice);
        }
        term.draw(|f| {
            let [head, body, foot] = Layout::vertical([
                Constraint::Length(4),
                Constraint::Min(1),
                Constraint::Length(3),
            ])
            .margin(1)
            .areas(f.area());
            let Some(choice) = &album else {
                f.render_widget(
                    Paragraph::new(vec![
                        Line::from(
                            "SOULSEEK   Reading the selected peer’s folder…"
                                .light_cyan()
                                .bold(),
                        ),
                        Line::from(track.label.clone()),
                        Line::from("Esc back".gray()),
                    ]),
                    head,
                );
                return;
            };
            let selection = choice.fetch.as_ref().unwrap();
            let listing = selection.album.as_ref().unwrap();
            f.render_widget(
                Paragraph::new(vec![
                    Line::from(
                        format!("SOULSEEK ALBUM   {}", listing.summary(&selection.format))
                            .light_cyan()
                            .bold(),
                    ),
                    Line::from(plain(&listing.folder).bold()),
                    Line::from(choice.detail.clone().gray()),
                ]),
                head,
            );
            let rows = listing.tracks.iter().map(|t| {
                let mark = if t.target == track.key() {
                    "★ "
                } else {
                    "  "
                };
                Line::from(vec![
                    mark.light_yellow(),
                    format!("{:>5}   ", length(t.seconds)).gray(),
                    plain(&t.name).into(),
                ])
            });
            let list = List::new(rows)
                .highlight_symbol("▸ ")
                .highlight_style(Style::default().bg(Color::DarkGray).bold());
            f.render_stateful_widget(list, body, &mut state);
            let instruction = match action {
                AlbumAction::Preview => "Preview · downloads disabled",
                AlbumAction::Select => "Enter select entire folder for bulk review",
                AlbumAction::Fetch => "y fetch entire folder to your albums folder and auto-import",
            };
            f.render_widget(
                Paragraph::new(vec![
                    Line::from(instruction.light_cyan().bold()),
                    Line::from(
                        "★ saved track   j/k scroll   Esc keep single   One peer · audio only"
                            .gray(),
                    ),
                ]),
                foot,
            );
        })?;
        if !event::poll(Duration::from_millis(180))? {
            continue;
        }
        let Event::Key(k) = event::read()? else {
            continue;
        };
        if k.kind == KeyEventKind::Release {
            continue;
        }
        match k.code {
            Key::Esc | Key::Char('q' | 'a') => return Ok(None),
            Key::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => return Ok(None),
            Key::Char('j') | Key::Down => state.select_next(),
            Key::Char('k') | Key::Up => state.select_previous(),
            Key::Char('g') | Key::Home => state.select_first(),
            Key::Char('G') | Key::End => state.select_last(),
            key if album.is_some()
                && k.kind == KeyEventKind::Press
                && matches!(
                    (&action, key),
                    (AlbumAction::Select, Key::Enter) | (AlbumAction::Fetch, Key::Char('y'))
                ) =>
            {
                return Ok(album);
            }
            _ => {}
        }
    }
}

pub fn show(
    term: &mut DefaultTerminal,
    db: &Inbox,
    request: Option<&Request>,
    preview: bool,
    priority: &AtomicI64,
    job: &mut Scheduler,
    home: &std::path::Path,
) -> Result<Option<Choice>> {
    let mut r = request.cloned();
    if let Some(r) = &r {
        priority.store(r.item.id, Ordering::Relaxed)
    }
    let mut bookmarks = saved(db)?;
    let mut rows = r.as_ref().map(choices).unwrap_or_else(|| bookmarks.clone());
    let mut state = ListState::default();
    state.select_first();
    let mut message = String::new();
    let mut confirming = false;
    let mut last = Instant::now();
    let mut release: Option<std::thread::JoinHandle<Result<Choice>>> = None;
    let mut albums = Vec::<Choice>::new();
    loop {
        if let Some(done) = job.tick(db, home) {
            message = done;
        }
        let busy = r.as_ref().is_some_and(|r| job.live(r.item.id).is_some());
        if !confirming {
            if last.elapsed() >= Duration::from_millis(600)
                && let Some(old) = &r
            {
                last = Instant::now();
                let Some(new) = queue::requests(db)?
                    .into_iter()
                    .find(|v| v.item.id == old.item.id)
                else {
                    return Ok(None);
                };
                if old.checked != new.checked
                    || old.artist_link() != new.artist_link()
                    || old.label() != new.label()
                {
                    let key = rows
                        .get(state.selected().unwrap_or(0))
                        .map(|v| v.key().to_owned());
                    rows = choices(&new);
                    rows.splice(0..0, albums.clone());
                    let selected = key
                        .and_then(|k| rows.iter().position(|c| c.key() == k))
                        .unwrap_or(0);
                    state.select(Some(selected));
                    r = Some(new);
                    message = "Updated results".into();
                }
            }
            if release.as_ref().is_some_and(|h| h.is_finished()) {
                match release
                    .take()
                    .unwrap()
                    .join()
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("Album lookup stopped")))
                {
                    Ok(album) => {
                        if let Some(pos) = rows.iter().position(|c| c.key() == album.key()) {
                            state.select(Some(pos));
                        } else {
                            albums.insert(0, album.clone());
                            rows.insert(0, album);
                            state.select_first();
                        }
                        message = "Containing release · Enter opens it, c saves it".into();
                    }
                    Err(e) => message = e.to_string(),
                }
            }
        }
        let i = state
            .selected()
            .unwrap_or(0)
            .min(rows.len().saturating_sub(1));
        state.select(Some(i));
        let current = rows.get(i);
        term.draw(|f|{
            let [head,body,detail,foot]=Layout::vertical([Constraint::Length(4),Constraint::Min(1),Constraint::Length(4),Constraint::Length(3)]).margin(1).areas(f.area());
            let title=if let Some(r)=&r{
                format!("OFFERS   {}   {}",length(r.meta.as_ref().map_or(0,|m|m.seconds)),plain(&r.label()))
            }else{"SHORTLIST   Saved pages · checkout happens in your browser".into()};
            let summary=r.as_ref().map(|r|match &r.offer{
                Some(o)=>format!("{}  {}",plain(&o.text),plain(&o.warning)),
                _=>"Looking up offers…".into()
            }).unwrap_or_else(||format!("{} saved links",rows.len()));
            let mode=if preview{"PREVIEW  "}else{""};
            f.render_widget(Paragraph::new(vec![
                Line::from(format!("{mode}{title}").light_cyan().bold()),
                Line::from(summary.gray()),
                Line::from(plain(&message).light_yellow())]),head);
            let list=List::new(rows.iter().map(|c|{
                let star=if bookmarks.iter().any(|b|b.key()==c.key()){"★ "}else{"  "};
                let color=if c.source=="Artist link"{Color::LightGreen}else if c.fetch.is_some(){Color::LightYellow}else{Color::LightCyan};
                Line::from(vec![star.into(),format!("{:<15}",c.source).fg(color),c.label.clone().into()])
            })).highlight_symbol("▸ ").highlight_style(Style::default().bg(Color::DarkGray).bold());
            f.render_stateful_widget(list,body,&mut state);
            if let Some(c)=current{
                let mut lines=vec![Line::from(c.label.clone().bold())];
                if let Some(info)=c.fetch.as_ref().and_then(Selection::peer_info) {
                    lines.push(Line::from(info.light_cyan()));
                }
                lines.push(Line::from(c.detail.clone().gray()));
                f.render_widget(Paragraph::new(lines).wrap(Wrap{trim:true}),detail);
            }else{f.render_widget(Paragraph::new("No saved links. Press c on an offer to save its page."),body);}
            let hint=if confirming && current.and_then(|c| c.fetch.as_ref()).is_some_and(|s| !s.backups.is_empty()) {
                "Fetch and auto-import? Failed peers retry in the same format.\ny confirm   Esc cancel"
            }else if confirming{
                "Fetch this exact recording to your singles folder and queue auto-import?\ny confirm   Esc cancel"
            }else if r.is_none(){
                "Enter open page   c remove   j/k move   Esc back"
            }else if current.is_some_and(Choice::soulseek) {
                "Enter review single   a preview full Soulseek album\nj/k move   r refresh   Esc back"
            }else if current.is_some_and(Choice::is_search) {
                "Enter open search in browser   r refresh offers\nj/k move   g/G first / last   Esc back"
            }else{
                "Enter open / review fetch   a find album   c save / remove page\nj/k move   g/G first / last   r refresh   Esc back"
            };
            f.render_widget(Paragraph::new(hint).light_cyan().wrap(Wrap{trim:true}),foot);
        })?;
        if !event::poll(Duration::from_millis(200))? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        if key.code == Key::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            return Ok(None);
        }
        if confirming {
            if key.code == Key::Char('y') && key.kind == KeyEventKind::Press {
                ensure!(!preview && !busy, "Downloads unavailable");
                return Ok(current.cloned());
            }
            confirming = false;
            message.clear();
            continue;
        }
        message.clear();
        match key.code {
            Key::Char('q') | Key::Esc => return Ok(None),
            Key::Char('j') | Key::Down => state.select_next(),
            Key::Char('k') | Key::Up => state.select_previous(),
            Key::Char('g') | Key::Home => state.select_first(),
            Key::Char('G') | Key::End => state.select_last(),
            Key::Char('r') if let Some(r) = &r => {
                db.0.execute(
                    "UPDATE details SET checked=NULL,offer=NULL WHERE id=?1",
                    [r.item.id],
                )?;
                priority.store(r.item.id, Ordering::Relaxed);
                message = "Refresh queued".into();
            }
            Key::Char('c') if let Some(c) = current => {
                match toggle(db, c) {
                    Ok(true) => message = "Saved locally · C on dashboard to review".into(),
                    Ok(false) => message = "Removed from shortlist".into(),
                    Err(e) => message = e.to_string(),
                }
                bookmarks = saved(db)?;
                if r.is_none() {
                    rows = bookmarks.clone()
                }
            }
            Key::Char('a')
                if r.is_some()
                    && release.is_none()
                    && let Some(c) = current =>
            {
                if c.soulseek() {
                    let action = if preview || busy {
                        AlbumAction::Preview
                    } else {
                        AlbumAction::Fetch
                    };
                    match review_album(term, db, home, job, c, action) {
                        Ok(Some(album)) => return Ok(Some(album)),
                        Ok(None) => {}
                        Err(e) => message = format!("Album · {e}"),
                    }
                } else if let Some(link) = c.url.clone()
                    && domain(&link, "bandcamp.com")
                    && link.contains("/track/")
                {
                    let label = request.context("Select a track")?.label();
                    release = Some(std::thread::spawn(move || {
                        let url = shop::album(&link)?;
                        let name = url.rsplit('/').next().unwrap_or_default().replace('-', " ");
                        Ok(Choice::page(
                            "BC album",
                            &format!("{name} · contains {label}"),
                            &url,
                        ))
                    }));
                    message = "Checking the Bandcamp release…".into();
                } else {
                    message = "Select a Bandcamp or Soulseek track to find its album".into()
                }
            }
            Key::Enter if let Some(c) = current => {
                if let Some(url) = &c.url {
                    message = match open_link(url) {
                        Ok(()) if c.is_search() => {
                            format!("Opened {} search in browser · offers unchanged", c.source)
                        }
                        Ok(()) => "Opened · finish in your browser".into(),
                        Err(e) => e.to_string(),
                    };
                } else if c.fetch.is_some() {
                    if preview {
                        message = "Preview · no downloads. Use live mode to fetch.".into()
                    } else if busy {
                        message = "Already fetching · B for status".into()
                    } else {
                        confirming = true;
                        message = "Check version, runtime and format before confirming".into()
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        discovery::{Meta, Offer},
        inbox::Link,
        shop::Hit,
    };
    use rusqlite::Connection;
    #[test]
    fn review_order_tracks_artist_and_keeps_shortlist_separate() -> Result<()> {
        let mut db = Inbox::init(Connection::open_in_memory()?)?;
        let mut link = Link::parse("https://soundcloud.com/artist/track")?;
        link.meta = Some(Meta {
            title: "Track [FREE DL]".into(),
            artist: "Artist".into(),
            buy: Some("https://hypeddit.com/example".into()),
            ..Default::default()
        });
        db.save(std::slice::from_ref(&link))?;
        let mut r = queue::requests(&db)?.remove(0);
        assert_eq!(shop::query(&r), "Artist Track");
        r.offer = Some(Offer {
            hits: vec![
                Hit {
                    backend: "bandcamp".into(),
                    url: "https://artist.bandcamp.com/track/test".into(),
                    ..Default::default()
                },
                Hit {
                    backend: "soulseek".into(),
                    item_ref: "soulseek:123:0:peer:file.flac".into(),
                    formats: Some(vec!["FLAC".into()]),
                    ..Default::default()
                },
            ],
            ..Default::default()
        });
        let choices = choices(&r);
        assert_eq!(
            choices
                .iter()
                .map(|c| c.source.as_str())
                .collect::<Vec<_>>(),
            [
                "Artist link",
                "BC track",
                "Slsk FLAC",
                "Bandcamp",
                "Beatport",
                "Amazon",
                "SC fallback",
                "Source"
            ]
        );
        assert_eq!(choices[0].key(), "https://hypeddit.com/example");
        assert_eq!(choices[6].key(), link.url);
        assert!(toggle(&db, &choices[2]).is_err());
        assert!(toggle(&db, &choices[1])?);
        assert_eq!(saved(&db)?[0].key(), choices[1].key());
        assert_eq!(queue::snapshot(&db)?[0].group, queue::Group::Need);
        assert!(!toggle(&db, &choices[1])?);
        assert!(saved(&db)?.is_empty());
        Ok(())
    }
}
