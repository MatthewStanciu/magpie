use crate::{
    catalog, discovery,
    inbox::Inbox,
    library::{Library, TARGET, View},
    library_ui, offers_ui,
    queue::{self, Group, Row},
    session::{LikeLoader, Status},
    sources::plain,
    transfers::Scheduler,
};
use anyhow::{Result, ensure};
use crossterm::event::{self, Event, KeyCode as Key, KeyEventKind, KeyModifiers};
use ratatui::{
    prelude::*,
    widgets::{List, ListState, Paragraph, Wrap},
};
use std::{
    path::Path,
    process::Command,
    sync::{
        atomic::{AtomicI64, Ordering},
        mpsc::Receiver,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

const TABS: [(Group, &str); 4] = [
    (Group::Need, "Wanted"),
    (Group::Downloaded, "Downloaded"),
    (Group::Filed, "Filed"),
    (Group::Excluded, "Excluded"),
];

pub(crate) fn open_link(raw: &str) -> Result<()> {
    let Some(url) = discovery::web(raw) else {
        anyhow::bail!("Not a web link")
    };
    ensure!(
        Command::new("open").arg(url).status()?.success(),
        "Browser unavailable"
    );
    Ok(())
}
fn info(row: &Row) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(plain(&row.label()).bold())];
    if row.group == Group::Excluded {
        let seconds = row.duration();
        let length = if seconds > 0 {
            format!("{}:{:02} · ", seconds / 60, seconds % 60)
        } else {
            String::new()
        };
        lines.push(Line::from(
            format!("{length}Excluded · x to restore, including tracks over 15 minutes")
                .light_yellow(),
        ));
        if let Some(r) = &row.request {
            lines.push(Line::from(plain(&r.item.url)));
        }
        if let Some(f) = &row.local {
            lines.push(Line::from(plain(&f.file.path.to_string_lossy())));
        }
        return lines;
    }
    if let Some(h) = &row.hint {
        if let Some(f) = &h.candidate {
            lines.push(Line::from(
                format!(
                    "Local · {} · {}s · {}",
                    plain(&f.file.label()),
                    f.file.seconds,
                    if f.file.filed { "Filed" } else { "On disk" }
                )
                .light_yellow(),
            ));
        } else {
            lines.push(Line::from(
                "Previous file missing · m choose file · M resume search".light_yellow(),
            ));
        }
        lines.push(Line::from(plain(&h.describe()).light_cyan()));
        return lines;
    }
    if let Some(f) = &row.local {
        lines.push(Line::from(
            plain(&f.file.path.to_string_lossy()).light_cyan(),
        ));
        let msg = if let Some(e) = &f.error {
            plain(e)
        } else if f.file.moved {
            "Old path missing · relocate in Rekordbox first".into()
        } else if f.file.filed {
            if crate::config::get().playlist_prefix.is_some() {
                "In Collection and a playlist in your series".into()
            } else {
                "In Rekordbox Collection".into()
            }
        } else if f.automatic() {
            "Queued for automatic filing when live and Rekordbox is closed".into()
        } else if f.file.track.is_some() {
            "In Collection · missing from your playlist series".into()
        } else {
            "Local file · not in Collection".into()
        };
        lines.push(Line::from(msg));
        if !f.file.album.is_empty() {
            lines.push(Line::from(format!("Album  {}", plain(&f.file.album))));
        }
    } else if let Some(r) = &row.request {
        if let Some(link) = r.artist_link() {
            lines.push(Line::from(format!("Artist link  {link}").light_cyan()));
        }
        if let Some(offer) = &r.offer {
            lines.push(Line::from(format!(
                "Offers  {}  {}",
                plain(&offer.text),
                plain(&offer.warning)
            )));
        }
        lines.push(Line::from(
            format!("{}  {}", r.item.source(), r.item.url).gray(),
        ));
    }
    lines
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Browse,
    Search,
    Edit,
    Match,
    Confirm,
    Album,
}

fn action(db: &Inbox, row: &Row, key: Key, preview: bool) -> Result<String> {
    if key == Key::Char('x') {
        row.toggle_excluded(db)?;
        return Ok(if row.group == Group::Excluded {
            "Restored"
        } else {
            "Excluded · restore with x in Excluded"
        }
        .into());
    }
    if key == Key::Char('o')
        && let Some(r) = &row.request
    {
        open_link(&r.item.url)?;
        return Ok("Opened source".into());
    }
    if row.group == Group::Excluded {
        return Ok(String::new());
    }
    if let Some(f) = &row.local {
        match key {
            Key::Enter | Key::Char('f') => {
                ensure!(
                    Command::new("open")
                        .arg("-R")
                        .arg(&f.file.path)
                        .status()?
                        .success(),
                    "Finder unavailable"
                );
            }
            Key::Char('a') | Key::Char('A') if !f.file.filed && !f.file.moved => {
                ensure!(!preview, "Preview only · no imports");
                let mut count = 0;
                for v in catalog::inventory(db)? {
                    let same = v.file.path == f.file.path;
                    let album = key == Key::Char('A')
                        && !f.file.album.is_empty()
                        && f.file.album == v.file.album
                        && f.file.path.parent() == v.file.path.parent();
                    if !v.file.filed && !v.file.moved && (same || album) {
                        catalog::decide(db, &v, "approved")?;
                        count += 1;
                    }
                }
                return Ok(format!("Queued {count} for import"));
            }
            _ => {}
        }
    } else if let Some(r) = &row.request {
        match key {
            Key::Enter | Key::Char('b') => {
                open_link(r.buy_link().unwrap_or(&r.item.url))?;
                return Ok("Opened in browser · complete any checkout or gate there".into());
            }
            Key::Char('v') => {
                if let Some(link) = r.offer.as_ref().and_then(|o| o.url.as_deref()) {
                    open_link(link)?
                } else {
                    return Ok("No alternate offer yet".into());
                }
            }
            Key::Char('r') => {
                db.0.execute(
                    "UPDATE details SET checked=NULL,offer=NULL WHERE id=?1",
                    [r.item.id],
                )?;
            }
            _ => {}
        }
    }
    Ok(String::new())
}

fn version(db: &Inbox) -> Result<i64> {
    Ok(db.0.query_row("PRAGMA data_version", [], |r| r.get(0))?)
}

pub fn run(
    db: &Inbox,
    home: &Path,
    preview: bool,
    rx: Receiver<Status>,
    worker: &JoinHandle<Result<()>>,
    priority: &AtomicI64,
    mut likes: Option<LikeLoader>,
) -> Result<()> {
    let mut status = [
        "Scanning files…".to_owned(),
        "Checking offers…".into(),
        String::new(),
    ];
    let mut version_seen = version(db)?;
    let mut rows = queue::snapshot(db)?;
    let mut tab = 0;
    let mut state = ListState::default();
    let mut mode = Mode::Browse;
    let mut filter = String::new();
    let mut input = String::new();
    let mut message = String::new();
    let mut refresh = false;
    let mut job = Scheduler::new(db, preview)?;
    let mut check = Instant::now();
    ratatui::run(|term| -> Result<()> {
        loop {
            let mut redraw = false;
            if let Some(loader) = &mut likes {
                loader.poll();
            }
            for (i, text) in rx.try_iter() {
                status[i] = text;
                redraw = true
            }
            if let Some(msg) = job.tick(db, home) {
                message = msg;
                refresh = true;
            }
            if worker.is_finished() {
                break;
            }
            let view = |list: &[Row], filter: &str| -> Vec<usize> {
                let f = filter.to_lowercase();
                list.iter()
                    .enumerate()
                    .filter(|(_, v)| {
                        v.group == TABS[tab].0
                            && (f.is_empty()
                                || v.label().to_lowercase().contains(&f)
                                || v.local.as_ref().is_some_and(|l| {
                                    l.file.path.to_string_lossy().to_lowercase().contains(&f)
                                }))
                    })
                    .map(|(i, _)| i)
                    .collect()
            };
            if (check.elapsed() >= Duration::from_millis(450) && mode == Mode::Browse) || refresh {
                check = Instant::now();
                let v = version(db)?;
                if v != version_seen || refresh {
                    let key = view(&rows, &filter)
                        .get(state.selected().unwrap_or(0))
                        .map(|&i| rows[i].key());
                    rows = queue::snapshot(db)?;
                    if let Some(key) = key
                        && let Some(pos) = view(&rows, &filter)
                            .iter()
                            .position(|&i| rows[i].key() == key)
                    {
                        state.select(Some(pos))
                    }
                    version_seen = v;
                    refresh = false;
                    redraw = true;
                }
            }
            let indices = view(
                &rows,
                if mode == Mode::Search {
                    &input
                } else {
                    &filter
                },
            );
            let pos = state
                .selected()
                .unwrap_or(0)
                .min(indices.len().saturating_sub(1));
            state.select(Some(pos));
            let current = indices.get(pos).map(|&i| &rows[i]);
            term.draw(|f|{
                let height=if likes.is_some(){6}else{5};
                let [head,body,detail,footer]=Layout::vertical([Constraint::Length(height),Constraint::Min(1),Constraint::Length(6),Constraint::Length(3)]).margin(1).areas(f.area());
                let title=if preview{"MAGPIE   PREVIEW"}else{"MAGPIE   AUTO-IMPORT ON"};
                let tabs=TABS.iter().enumerate().map(|(i,(g,name))|{
                    let text=format!(" {name} {} ",rows.iter().filter(|r|r.group==*g).count());
                    if tab==i{text.black().on_light_cyan().bold()}else{text.gray()}
                }).collect::<Vec<_>>();
                let fetching=current.and_then(|r|r.request.as_ref()).and_then(|r|job.live(r.item.id)).map(|j|j.status());
                let log=if !message.is_empty(){&message}else if let Some(f)=&fetching{f}else if !status[2].is_empty(){&status[2]}else{&status[1]};
                let mut header = vec![
                    Line::from(vec![title.bold().light_cyan(),"   ".into(),status[0].as_str().into()]),
                    Line::from(tabs),Line::from(job.summary().light_cyan()),Line::from(plain(log).light_yellow()),
                    Line::from(if filter.is_empty(){format!("{} items   ·   / search   ·   l library",indices.len())}else{format!("{} matches   /{filter}   Esc clear",indices.len())}).gray()
                ];
                if let Some(loader) = &likes {
                    header.insert(2, Line::from(vec!["SoundCloud   ".light_cyan(), loader.label.as_str().into()]));
                }
                f.render_widget(Paragraph::new(header),head);
                if let Some(r)=current{
                    let list=List::new(indices.iter().map(|&i|{
                        let row=&rows[i];
                        let color=match row.status(){"Artist ↗"|"Filed"=>Color::LightGreen,"Retry"|"Relocate"=>Color::LightRed,"Review"=>Color::LightYellow,_=>Color::LightBlue};
                        let progress=row.request.as_ref().and_then(|r|job.live(r.item.id)).map(|j|j.status().split(" · peer ").next().unwrap_or_default().to_string());
                        if let Some(text)=progress {Line::from(vec!["↓ ".light_cyan(),text.light_green(),"  ".into(),plain(&row.label()).into()])}
                        else {Line::from(vec![format!("{:<11}",row.status()).fg(color),plain(&row.label()).into()])}
                    })).highlight_symbol("▸ ").highlight_style(Style::default().bg(Color::DarkGray).bold());
                    f.render_stateful_widget(list,body,&mut state);
                    f.render_widget(Paragraph::new(info(r)).wrap(Wrap{trim:true}),detail);
                }else{f.render_widget(Paragraph::new("No items here."),body);}
                let hint=match mode{
                    Mode::Search=>format!("Search   {input}▏"),
                    Mode::Edit=>format!("Artist and title   {input}▏"),
                    Mode::Match=>format!("Match unique local path fragment (empty clears)   {input}▏"),
                    Mode::Confirm=>"Queue this file for automatic import?   y yes   Esc cancel".into(),
                    Mode::Album=>"Queue this album in the same folder?   y yes   Esc cancel".into(),
                    Mode::Browse=>{
                        let keys=if TABS[tab].0 == Group::Excluded {"x restore   o source"}
                        else if current.and_then(|r|r.hint.as_ref()).is_some_and(|h|h.candidate.is_some()) {"y confirm   f Finder   M dismiss   m choose file   e edit"}
                        else if current.is_some_and(|r|r.hint.is_some()) {"M resume search   m choose file   e edit"}
                        else if let Some(entry)=current.and_then(|r|r.local.as_ref()){
                            if entry.file.filed || entry.file.moved {"f Finder   o source   m match"}
                            else if preview{"f Finder   m match   Preview only"}
                            else{"a queue   A album   f Finder   m match"}
                        }else{"B batch (d downloads)  Enter offers  b primary  C saved  o source  e edit  m match  r retry"};
                        let exclude = if TABS[tab].0 == Group::Excluded {""} else {"x exclude   "};
                        format!("{keys}\n{exclude}Tab group   j/k move   / search   l library   p pause/resume   q quit")
                    }
                };
                f.render_widget(Paragraph::new(hint).wrap(Wrap{trim:true}),footer);
            })?;
            if !event::poll(Duration::from_millis(if redraw { 80 } else { 240 }))? {
                continue;
            }
            let Event::Key(key) = event::read()? else {
                continue;
            };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            if key.code == Key::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                break;
            }
            message.clear();
            if mode == Mode::Confirm || mode == Mode::Album {
                if key.code == Key::Char('y')
                    && let Some(row) = current
                {
                    message = action(
                        db,
                        row,
                        Key::Char(if mode == Mode::Album { 'A' } else { 'a' }),
                        preview,
                    )
                    .unwrap_or_else(|e| e.to_string());
                    refresh = true;
                }
                mode = Mode::Browse;
                continue;
            }
            if mode != Mode::Browse {
                match key.code {
                    Key::Esc => mode = Mode::Browse,
                    Key::Enter => {
                        if mode == Mode::Search {
                            filter = input.clone();
                            state.select_first();
                        } else if let Some(r) = current.and_then(|v| v.request.as_ref()) {
                            if mode == Mode::Edit {
                                queue::edit(db, r.item.id, &input)?;
                                priority.store(r.item.id, Ordering::Relaxed);
                            } else if input.trim().is_empty() {
                                queue::bind(db, r.item.id, None)?;
                            } else {
                                let files = catalog::inventory(db)?;
                                let hits: Vec<_> = files
                                    .iter()
                                    .filter(|v| {
                                        v.file
                                            .path
                                            .to_string_lossy()
                                            .to_lowercase()
                                            .contains(&input.to_lowercase())
                                    })
                                    .collect();
                                if let [hit] = hits.as_slice() {
                                    queue::bind(db, r.item.id, Some(hit))?;
                                } else {
                                    message = format!(
                                        "{} files match · enter a unique fragment",
                                        hits.len()
                                    );
                                    continue;
                                }
                            }
                            refresh = true;
                        }
                        mode = Mode::Browse;
                    }
                    Key::Backspace => {
                        input.pop();
                    }
                    Key::Char(c) if !c.is_control() => input.push(c),
                    _ => {}
                }
                continue;
            }
            match key.code {
                Key::Esc if !filter.is_empty() => filter.clear(),
                Key::Char('q') | Key::Esc => break,
                Key::Char('L') => {
                    if let Some(loader) = &mut likes {
                        loader.load();
                    } else {
                        message = "Run magpie setup to connect a SoundCloud profile.".into();
                    }
                }
                Key::Char('p') => message = job.toggle_pause(db).unwrap_or_else(|e| e.to_string()),
                Key::Char('B') => {
                    match crate::batch_ui::show(term, db, home, preview, &mut job) {
                        Ok(None) => break,
                        Ok(Some(msg)) => message = msg,
                        Err(e) => message = format!("{e:#}"),
                    }
                    refresh = true;
                }
                Key::Char('C') => {
                    if let Err(e) =
                        offers_ui::show(term, db, None, preview, priority, &mut job, home)
                    {
                        message = e.to_string()
                    }
                    refresh = true;
                }
                Key::Char('y' | 'M' | 'b' | 'v' | 'f') | Key::Enter
                    if current.is_some_and(|r| r.hint.is_some() && r.group != Group::Excluded) =>
                {
                    let row = current.unwrap();
                    let hit = row.hint.as_ref().unwrap().candidate.as_ref();
                    message = match key.code {
                        Key::Char('f') if hit.is_some() => Command::new("open")
                            .arg("-R")
                            .arg(&hit.unwrap().file.path)
                            .status()
                            .map(|s| {
                                if s.success() {
                                    "Shown in Finder".into()
                                } else {
                                    "Finder unavailable".into()
                                }
                            })
                            .map_err(Into::into),
                        Key::Char('y') if hit.is_some() => {
                            queue::bind(db, row.request.as_ref().unwrap().item.id, hit)
                                .map(|_| "Matched local file".to_string())
                        }
                        Key::Char('M') => {
                            queue::dismiss(db, row).map(|_| "Suggestion dismissed".to_string())
                        }
                        _ => Ok(
                            "Review the local match · y confirm · M dismiss · m choose file".into(),
                        ),
                    }
                    .unwrap_or_else(|e| e.to_string());
                    refresh = true;
                }
                Key::Enter | Key::Char('v')
                    if TABS[tab].0 == Group::Need
                        && let Some(r) = current.and_then(|row| row.request.as_ref()) =>
                {
                    match offers_ui::show(term, db, Some(r), preview, priority, &mut job, home) {
                        Ok(Some(choice)) => match job.enqueue(db, r, choice) {
                            Ok(msg) => message = msg,
                            Err(e) => message = e.to_string(),
                        },
                        Ok(None) => {}
                        Err(e) => message = e.to_string(),
                    }
                    refresh = true;
                }
                Key::Tab | Key::Right | Key::Left | Key::BackTab => {
                    tab =
                        (tab + if matches!(key.code, Key::Left | Key::BackTab) {
                            TABS.len() - 1
                        } else {
                            1
                        }) % TABS.len();
                    filter.clear();
                    state.select_first();
                }
                Key::Char('k') | Key::Up => state.select_previous(),
                Key::Char('j') | Key::Down => state.select_next(),
                Key::Char('g') | Key::Home => state.select_first(),
                Key::Char('G') | Key::End => state.select_last(),
                Key::Char('/') => {
                    mode = Mode::Search;
                    input.clear();
                    state.select_first();
                }
                Key::Char('m' | 'e') if current.is_some_and(|r| r.request.is_some()) => {
                    mode = if key.code == Key::Char('m') {
                        Mode::Match
                    } else {
                        Mode::Edit
                    };
                    input.clear();
                }
                Key::Char('a' | 'A')
                    if !preview
                        && TABS[tab].0 != Group::Excluded
                        && current
                            .and_then(|r| r.local.as_ref())
                            .is_some_and(|v| !v.file.moved && !v.file.filed) =>
                {
                    mode = if key.code == Key::Char('a') {
                        Mode::Confirm
                    } else {
                        Mode::Album
                    };
                }
                Key::Char('l') => match Library::scan(home, TARGET) {
                    Ok(lib) => {
                        library_ui::with_tick(term, home, TARGET, lib, View::Unimported, || {
                            job.tick(db, home)
                        })?
                    }
                    Err(e) => message = format!("{e:#}"),
                },
                _ => {
                    if let Some(row) = current {
                        if key.code == Key::Char('r')
                            && let Some(r) = &row.request
                        {
                            priority.store(r.item.id, Ordering::Relaxed);
                        }
                        message =
                            action(db, row, key.code, preview).unwrap_or_else(|e| e.to_string());
                        refresh = true;
                    }
                }
            }
        }
        Ok(())
    })
}
