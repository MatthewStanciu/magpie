use crate::{
    bandcamp,
    batch::{self, Entry, Pick, Plan, Prices},
    dashboard::open_link,
    inbox::Inbox,
    offers_ui::{AlbumAction, Choice, choices, review_album},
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
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
    process::Command,
    sync::mpsc,
    time::{Duration, Instant},
};

// On macOS Chromium assigns a keyless unpacked extension its ID from the
// absolute directory path, encoding the first 128 SHA-256 bits as a..p.
fn review_command(dir: &Path) -> Command {
    let hash = Sha256::digest(dir.as_os_str().as_encoded_bytes());
    let id: String = hash[..16]
        .iter()
        .flat_map(|byte| [byte >> 4, byte & 15])
        .map(|digit| char::from(b'a' + digit))
        .collect();
    let mut cmd = Command::new("/usr/bin/open");
    cmd.args(["-a", "Arc"])
        .arg(format!("chrome-extension://{id}/review.html"));
    cmd
}

fn review_status(n: usize, launch: impl FnOnce() -> bool) -> String {
    if n == 0 {
        "No approved Bandcamp pages".into()
    } else if launch() {
        format!("Opening Magpie Cart in Arc · {n} pages · n for other links")
    } else {
        format!("{n} pages ready · open Arc → Extensions → Magpie Cart")
    }
}

fn open_cart(n: usize) -> String {
    review_status(n, || {
        Path::new(batch::CART_DIR)
            .canonicalize()
            .ok()
            .and_then(|dir| review_command(&dir).status().ok())
            .is_some_and(|status| status.success())
    })
}

#[test]
fn review_opens_only_a_nonempty_cart_in_arc() {
    let cmd = review_command(Path::new("/tmp/magpie-cart"));
    assert_eq!(cmd.get_program(), "/usr/bin/open");
    let args: Vec<_> = cmd.get_args().collect();
    assert_eq!(args[0], "-a");
    assert_eq!(args[1], "Arc");
    assert_eq!(
        args[2],
        "chrome-extension://hlbpjmknkopbmipcpbaanmbfnfcnomic/review.html"
    );
    assert!(review_status(0, || panic!("empty cart opened")).contains("No approved"));
    assert!(review_status(2, || true).contains("Opening"));
    assert!(review_status(2, || false).contains("Extensions"));
}

pub(crate) fn switch_release(e: &mut Entry, db: &Inbox, prices: &Prices) -> Result<()> {
    if let Some(track) = e.pick.track.clone() {
        return e.change(db, Pick::new(track));
    }
    let link = e
        .pick
        .bc()
        .filter(|v| v.contains("/track/"))
        .context("Select a Bandcamp track first")?;
    let url = prices
        .get(&link)
        .context("Looking up the release · try again shortly")?
        .album
        .as_ref()
        .context("No containing release found · check in browser")?;
    let mut p = Pick::new(Choice::page(
        "BC album",
        &format!("Containing album for {}", e.req.label()),
        url,
    ));
    p.track = e.pick.choice.clone();
    e.change(db, p)
}

fn select_album(
    term: &mut DefaultTerminal,
    db: &Inbox,
    home: &Path,
    job: &mut Scheduler,
    e: &mut Entry,
    track: &Choice,
) -> Result<bool> {
    ensure!(!e.locked(), "Already queued or saved");
    if let Some(album) = review_album(term, db, home, job, track, AlbumAction::Select)? {
        let mut pick = Pick::new(album);
        pick.track = Some(track.clone());
        e.change(db, pick)?;
        return Ok(true);
    }
    Ok(false)
}

fn clipboard(plan: &str) -> Result<()> {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let mut child = Command::new("/usr/bin/pbcopy")
        .stdin(Stdio::piped())
        .spawn()?;
    child
        .stdin
        .take()
        .context("No clipboard")?
        .write_all(plan.as_bytes())?;
    ensure!(child.wait()?.success(), "Could not copy cart");
    Ok(())
}

fn pasted_release(raw: &str) -> Result<Choice> {
    let raw = raw.trim();
    ensure!(
        !raw.chars().any(char::is_whitespace),
        "Copy a single Bandcamp URL first"
    );
    let url = bandcamp::canonical(raw).context("Copy a Bandcamp album or track URL first")?;
    let kind = if url.contains("/album/") {
        "BC album"
    } else {
        "BC track"
    };
    Ok(Choice::page(kind, "Pasted Bandcamp release", &url))
}

#[test]
fn paste_accepts_only_one_release() -> Result<()> {
    let c = pasted_release("https://artist.bandcamp.com/album/title?from=search\n")?;
    assert_eq!(c.key(), "https://artist.bandcamp.com/album/title");
    assert!(!c.is_search());
    assert!(pasted_release("https://bandcamp.com/search?q=artist").is_err());
    assert!(pasted_release("https://notbandcamp.com/album/title").is_err());
    assert!(
        pasted_release("https://a.bandcamp.com/track/title\nhttps://b.bandcamp.com/album/name")
            .is_err()
    );
    Ok(())
}

fn describe(p: &Pick, prices: &Prices) -> String {
    let Some(c) = &p.choice else {
        return "Enter to choose a source".into();
    };
    if let Some(url) = p.bc() {
        let kind = if url.contains("/album/") {
            "Album"
        } else {
            "Track"
        };
        let info = prices.get(&url);
        let name = info
            .map(|r| format!("{} — {}", r.artist, r.title))
            .unwrap_or_else(|| c.label.clone());
        let mut detail = format!("{kind} {}", batch::price_label(p, prices));
        if let Some(track) = p.track.clone() {
            let t = Pick::new(track);
            detail += &format!("  ·  a switch to track {}", batch::price_label(&t, prices));
        }
        if let Some(album) = info.and_then(|r| r.album.as_ref()) {
            let cost = prices
                .get(album)
                .and_then(|r| r.cents.map(|n| batch::money(&r.currency, n)))
                .unwrap_or_else(|| "?".into());
            detail += &format!("  ·  a album {cost}");
        }
        return format!("{detail}  ·  {name}");
    }
    if let Some(info) = p.fetch().and_then(|s| s.peer_info()) {
        return format!("{} · {info} · {}", c.source, c.label);
    }
    format!("{}  {}", c.source, c.label)
}
fn badge(e: &Entry) -> String {
    match e.state.as_str() {
        "pick" => "[✓] Include",
        "skip" => "[ ] Manual",
        "review" => "[ ] Review",
        "failed" => "[!] Failed",
        "running" => "[↓] Fetching",
        "queued" => "[·] Queued",
        "browser" => "[↗] Browser",
        "opened" => "[↗] Opened",
        "saved" => "[✓] Saved",
        _ => "Waiting",
    }
    .into()
}

fn open_page(db: &Inbox, e: &mut Entry, preview: bool) -> Result<String> {
    let url = e
        .pick
        .choice
        .as_ref()
        .and_then(|c| c.url.as_ref())
        .context("Select a browser source with Enter")?;
    open_link(url)?;
    if e.page() && !preview {
        e.set(db, "opened", "Waiting for a matching file in Downloads")?
    }
    Ok("Complete checkout or download in the browser".into())
}

// Look up one release at a time off the UI thread. Pages never get opened
// by an automatic refresh. Failed prices remain unknown, never free.
#[derive(Default)]
struct Lookup {
    attempted: HashSet<String>,
    work: Option<mpsc::Receiver<(String, Result<bandcamp::Release>)>>,
}
impl Lookup {
    fn tick(&mut self, db: &Inbox, prices: &mut Prices, rows: &[Entry], pos: usize) -> Result<()> {
        if let Some(rx) = &self.work {
            match rx.try_recv() {
                Ok((url, info)) => {
                    self.work = None;
                    let info = info?;
                    db.0.execute(
                        "INSERT OR REPLACE INTO releases(url,info) VALUES(?1,?2)",
                        params![url, serde_json::to_string(&info)?],
                    )?;
                    prices.insert(url, info);
                }
                Err(mpsc::TryRecvError::Empty) => return Ok(()),
                Err(_) => {
                    self.work = None;
                    anyhow::bail!("Release lookup stopped")
                }
            }
        }
        for e in rows
            .iter()
            .skip(pos)
            .chain(rows.iter().take(pos))
            .filter(|e| e.state != "skip")
        {
            let Some(url) = e.pick.bc() else { continue };
            let parent = prices.get(&url).and_then(|p| p.album.clone());
            let track = e
                .pick
                .track
                .as_ref()
                .and_then(|t| bandcamp::canonical(t.key()));
            for u in Some(url).into_iter().chain(parent).chain(track) {
                if prices.contains_key(&u) || !self.attempted.insert(u.clone()) {
                    continue;
                }
                let (tx, rx) = mpsc::channel();
                self.work = Some(rx);
                let request = e.req.clone();
                std::thread::spawn(move || {
                    let v = batch::lookup(&u, &request);
                    let _ = tx.send((u, v));
                });
                return Ok(());
            }
        }
        Ok(())
    }
}

enum Mode {
    Browse,
    Choose(Vec<Choice>, ListState),
    Amount(String),
    Confirm(Plan, ListState),
    Reset(BTreeMap<i64, String>, ListState),
    Cancel(HashSet<i64>, ListState),
    Retry,
}
fn navigate(key: Key, state: &mut ListState) -> bool {
    match key {
        Key::Char('j') | Key::Down => state.select_next(),
        Key::Char('k') | Key::Up => state.select_previous(),
        Key::Char('g') | Key::Home => state.select_first(),
        Key::Char('G') | Key::End => state.select_last(),
        _ => return false,
    }
    true
}

pub fn show(
    term: &mut DefaultTerminal,
    db: &Inbox,
    home: &Path,
    preview: bool,
    job: &mut Scheduler,
) -> Result<Option<String>> {
    let (mut rows, mut review) = batch::entries_with_review(db)?;
    let mut prices = batch::prices(db)?;
    let mut state = ListState::default();
    let mut mode = Mode::Browse;
    let mut message = String::new();
    let mut lookup = Lookup::default();
    let mut downloads_only = false;
    let mut refresh = Instant::now();
    let mut dirty = false;
    let mut jump = false;
    loop {
        if let Some(msg) = job.tick(db, home) {
            if !msg.is_empty() {
                message = msg;
            }
            dirty = true;
        }
        if matches!(mode, Mode::Browse) && (dirty || refresh.elapsed() > Duration::from_millis(950))
        {
            let id = rows
                .get(state.selected().unwrap_or_default())
                .map(Entry::id);
            (rows, review) = batch::entries_with_review(db)?;
            if downloads_only {
                rows.retain(|e| {
                    matches!(e.state.as_str(), "queued" | "running" | "failed")
                        || (e.state == "skip" && e.pick.fetch().is_some())
                });
                rows.sort_by_key(|e| match e.state.as_str() {
                    "running" => 0,
                    "queued" => 1,
                    "failed" => 2,
                    _ => 3,
                });
            }
            if std::mem::take(&mut jump) {
                state.select_first();
            } else if let Some(i) = rows.iter().position(|e| Some(e.id()) == id) {
                state.select(Some(i))
            }
            refresh = Instant::now();
            dirty = false;
        }
        let pos = state
            .selected()
            .unwrap_or_default()
            .min(rows.len().saturating_sub(1));
        state.select(Some(pos));
        if !matches!(
            mode,
            Mode::Confirm(..) | Mode::Reset(..) | Mode::Cancel(..) | Mode::Retry
        ) && let Err(e) = lookup.tick(db, &mut prices, &rows, pos)
        {
            message = e.to_string()
        }
        let mut plan = Plan::new(&rows, &prices);
        let displayed = match &mode {
            Mode::Confirm(p, _) => p,
            _ => &plan,
        };
        let rates = if displayed.needs_fx() {
            bandcamp::Rates::for_display()
        } else {
            None
        };
        let total = displayed.usd_total(rates);
        let breakdown = if displayed.needs_fx() {
            displayed
                .totals
                .iter()
                .map(|(c, n)| batch::money(c, *n))
                .collect::<Vec<_>>()
                .join("  ")
        } else {
            String::new()
        };
        let cur = rows.get(pos);
        let status = |s: &str| rows.iter().filter(|r| r.state == s).count();
        let pending = status("running") + status("queued");
        let active = job.summary();
        term.draw(|f|{
            let [head,body,details,foot]=Layout::vertical([Constraint::Length(5),Constraint::Min(1),Constraint::Length(5),Constraint::Length(3)]).margin(1).areas(f.area());
            let title=if preview{"MAGPIE   BATCH PREVIEW"}else if downloads_only{"MAGPIE   DOWNLOADS"}else{"MAGPIE   ACQUIRE"};
            let summary=match &mode {
                Mode::Reset(targets,..)=>format!("Reset Bandcamp batch · {} entries · j/k scroll",targets.len()),
                Mode::Cancel(ids,..)=>format!("Cancel up to {} downloads? · j/k scroll",ids.len()),
                Mode::Retry=>"Queue this exact recording and its listed backups?".into(),
                Mode::Confirm(p,_)=>format!("Confirm · {} · j/k scroll",p.summary()),
                _ if downloads_only=>"Active transfers first · d for all sources".into(),
                _ if review>0=>format!("{review} local matches held for review in Wanted · {}",plan.summary()),
                _=>plan.summary()
            };
            let counts=if downloads_only {format!("{pending} pending · {} failed · {} manual",status("failed"),status("skip"))}
                else{format!("{} wanted · {} browser · {} opened · {pending} pending · {} failed · {} manual",rows.len(),status("browser"),status("opened"),status("failed"),status("skip"))};
            f.render_widget(Paragraph::new(vec![
                Line::from(format!("{title}   {counts}").light_cyan().bold()),
                Line::from(active.clone().light_green().bold()),
                if downloads_only {Line::from("Space cancel one   X cancel all   p pause/resume   r retry")} else {Line::from(vec![total.light_green().bold(),"   ".into(),breakdown.gray()])},
                Line::from(summary),Line::from(plain(&message).light_yellow())
            ]),head);
            let style=Style::default().bg(Color::DarkGray).bold();
            let mut detail=vec![];
            let mut hint=if downloads_only {"d all sources   Space stop/toggle   r requeue   p pause/resume\nX cancel all   Esc back   q quit".to_owned()}else{"d downloads  p pause/resume  Space stop/toggle  X cancel all  r retry  x manual\nEnter sources  a album/track  $ price  b Bandcamp  B all  n next  o open\nc copy  C reset Bandcamp  Esc back  q quit".to_owned()};
            let row_line=|e:&Entry|{
                if let Some(j)=job.live(e.id()) {
                    let progress=j.status();
                    let short=progress.split(" · peer ").next().unwrap_or_default();
                    let source=if j.target().starts_with("soulseek:") {"Soulseek"} else if e.pick.choice.as_ref().is_some_and(|c| c.source=="Direct audio") {"Direct"} else {"SC"};
                    return Line::from(vec![format!("↓ {source:<9}").light_cyan(),format!("{short}  ").light_green(),plain(&e.req.label()).into()]);
                }
                let covered=plan.covered.contains(&e.id());
                let mark=if preview && e.state=="running" {"[·] Resume".into()} else if job.paused() && e.state=="queued" {"[Ⅱ] Paused".into()} else if covered{"↳ Overlap".into()}else{badge(e)};
                let color=if covered || e.state=="skip"{Color::DarkGray}else{match e.state.as_str(){
                    "failed"=>Color::LightRed,"review"=>Color::LightYellow,"pick"=>Color::LightGreen,_=>Color::LightBlue
                }};
                let source=e.pick.choice.as_ref().map(|c|c.source.as_str()).unwrap_or("—");
                let kind=if let Some(u)=e.pick.bc(){if u.contains("/album/"){"BC album"}else{"BC track"}}else{source};
                Line::from(vec![format!("{mark:<14}").fg(color),format!("{kind:<14}").light_cyan(),
                    format!("{:<13}",batch::price_label(&e.pick,&prices)).gray(),plain(&e.req.label()).into()])
            };
            if let Mode::Choose(options,which)=&mut mode{
                let i=which.selected().unwrap_or_default().min(options.len().saturating_sub(1));
                which.select(Some(i));
                let list=List::new(options.iter().map(|o|Line::from(vec![format!("{:<16}",o.source).light_cyan(),o.label.clone().into()])))
                    .highlight_symbol("▸ ").highlight_style(style);
                f.render_stateful_widget(list,body,which);
                if let Some(o)=options.get(i){
                    if let Some(info)=o.fetch.as_ref().and_then(|s|s.peer_info()) {
                        detail.push(Line::from(info.light_cyan()));
                    }
                    if o.is_search() {
                        detail.push(Line::from("Opens your browser and keeps your current selection.".light_yellow()));
                    }
                    detail.push(Line::from(plain(&o.detail)))
                }
                let action = if options.get(i).is_some_and(Choice::is_search) {"open search in browser"} else {"use this exact source"};
                hint=format!("Enter {action}   j/k move   Esc cancel\nv use copied Bandcamp album or track URL");
                if options.get(i).is_some_and(Choice::soulseek) { hint="Enter use single   a preview full Soulseek album   Esc cancel\nj/k move   v use copied Bandcamp link".into(); }
            }else if let Mode::Cancel(ids,scroll)=&mut mode{
                let list=List::new(rows.iter().filter(|e|ids.contains(&e.id())).map(row_line)).highlight_symbol("▸ ").highlight_style(style);
                f.render_stateful_widget(list,body,scroll);
                detail.push(Line::from("Cancel all queued and active downloads, including paused items?".bold()));
                detail.push(Line::from("Stops local fetches, requests cancellation on sky and sets these items to Manual."));
                detail.push(Line::from("Saved files, browser approvals and Bandcamp stay unchanged.".light_yellow()));
                hint="y cancel all downloads   Esc keep queue".into();
            }else if let Mode::Reset(targets,scroll)=&mut mode{
                let list=List::new(rows.iter().filter(|e|targets.contains_key(&e.id())).map(row_line)).highlight_symbol("▸ ").highlight_style(style);
                f.render_stateful_widget(list,body,scroll);
                detail.push(Line::from("Return these releases to Include and clear Magpie Cart approvals?".bold()));
                detail.push(Line::from("Keeps release choices and prices. Your Bandcamp website cart stays unchanged."));
                detail.push(Line::from("Approve again before downloading album ZIPs for automatic filing.".light_yellow()));
                hint="y reset Bandcamp batch   Esc cancel".into();
            }else if let Mode::Confirm(p,scroll)=&mut mode{
                let list=List::new(p.work.iter().map(row_line)).highlight_symbol("▸ ").highlight_style(style);
                f.render_stateful_widget(list,body,scroll);
                if let Some(e)=p.work.get(scroll.selected().unwrap_or_default()){detail.push(Line::from(plain(&describe(&e.pick,&prices)).bold()))}
                if p.work.iter().any(|e|e.pick.bc().is_some()) {
                    detail.push(Line::from("Magpie Cart opens in Arc for review. No payment is submitted."));
                }
                if p.work.len()>p.pages {
                    detail.push(Line::from("Fetch singles to dj and full albums to albums, then auto-file."));
                }
                if p.work.iter().any(|e|e.pick.fetch().is_some_and(|s|!s.backups.is_empty())) {
                    detail.push(Line::from("Failed peers retry automatically in the same format.".light_cyan()));
                }
                detail.push(Line::from("Albums include all tracks. Only approve downloads you have permission to make.".light_yellow()));
                hint="y approve this list   Esc cancel".into();
            }else if let Some(e)=cur{
                let list=List::new(rows.iter().map(row_line)).highlight_symbol("▸ ").highlight_style(style);
                f.render_stateful_widget(list,body,&mut state);
                if let Some(j)=job.live(e.id()) {detail.push(Line::from(j.status().light_green().bold()));}
                if matches!(mode,Mode::Retry){hint="y queue just this download   Esc back".into();}
                detail.push(Line::from(plain(&describe(&e.pick,&prices)).bold()));
                if !e.note.is_empty(){detail.push(Line::from(plain(&e.note).light_yellow()))}
                if let Some(c)=&e.pick.choice{detail.push(Line::from(plain(&c.detail).gray()))}
                if let Mode::Amount(input)=&mode{hint=format!("Offer amount in release currency  {input}▏   Enter save   empty resets   Esc cancel")}
            }else{f.render_widget(Paragraph::new(if downloads_only {"No downloads waiting. Press d for all sources."} else {"Nothing outstanding. Check Downloaded and Filed."}),body)}
            f.render_widget(Paragraph::new(detail).wrap(Wrap{trim:true}),details);
            f.render_widget(Paragraph::new(hint).light_cyan().wrap(Wrap{trim:true}),foot);
        })?;
        if !event::poll(Duration::from_millis(220))? {
            continue;
        }
        let Event::Key(k) = event::read()? else {
            continue;
        };
        if k.kind == KeyEventKind::Release {
            continue;
        }
        if k.code == Key::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) {
            return Ok(None);
        }
        message.clear();
        let key = k.code;
        if k.kind == KeyEventKind::Repeat
            && !matches!(key, Key::Down | Key::Up | Key::Char('j' | 'k'))
        {
            continue;
        }
        let was_browsing = matches!(mode, Mode::Browse);
        let cart_edit = matches!(mode, Mode::Browse | Mode::Choose(..) | Mode::Amount(..))
            && rows
                .get(pos)
                .is_some_and(|e| e.page() && e.pick.bc().is_some());
        let mut launch_cart = false;
        let before = db.0.total_changes();
        let result = (|| -> Result<()> {
            match &mut mode {
                Mode::Cancel(ids, scroll) => {
                    if navigate(key, scroll) {
                        return Ok(());
                    }
                    let ids = std::mem::take(ids);
                    mode = Mode::Browse;
                    dirty = true;
                    if key == Key::Char('y') {
                        message = job.cancel(db, &ids)?
                    }
                    return Ok(());
                }
                Mode::Retry => {
                    mode = Mode::Browse;
                    dirty = true;
                    if key == Key::Char('y') {
                        let e = &rows[pos];
                        message = job.retry(db, e)?;
                    }
                    return Ok(());
                }
                Mode::Reset(targets, scroll) => {
                    if navigate(key, scroll) {
                        return Ok(());
                    }
                    let expected = std::mem::take(targets);
                    mode = Mode::Browse;
                    dirty = true;
                    if key == Key::Char('y') {
                        let n = batch::reset_bandcamp(db, home, preview, Some(&expected))?;
                        message = format!("{n} returned to Include · b to review Bandcamp again");
                    }
                    return Ok(());
                }
                Mode::Confirm(p, scroll) => {
                    if navigate(key, scroll) {
                        return Ok(());
                    }
                    let selected = std::mem::take(p);
                    mode = Mode::Browse;
                    if key == Key::Char('y') {
                        selected.approve(db, preview)?;
                        launch_cart = selected.work.iter().any(|e| e.pick.bc().is_some());
                        dirty = true;
                        message = "Approved · n for browser pages".into();
                    }
                    return Ok(());
                }
                Mode::Choose(options, which) => {
                    if navigate(key, which) {
                        return Ok(());
                    }
                    if key == Key::Char('a')
                        && let Some(o) = options
                            .get(which.selected().unwrap_or_default())
                            .filter(|o| o.soulseek())
                    {
                        if select_album(term, db, home, job, &mut rows[pos], o)? {
                            mode = Mode::Browse;
                        }
                    } else if key == Key::Char('v') {
                        let out = std::process::Command::new("/usr/bin/pbpaste").output()?;
                        ensure!(out.status.success(), "Could not read clipboard");
                        let release = pasted_release(std::str::from_utf8(&out.stdout)?)?;
                        rows[pos].change(db, Pick::new(release))?;
                        mode = Mode::Browse;
                        message =
                            "Bandcamp link selected · verify the release before approval".into();
                    } else if key == Key::Enter
                        && let Some(o) = options.get(which.selected().unwrap_or_default())
                    {
                        if o.is_search() {
                            open_link(o.key())?;
                            message = format!(
                                "Opened {} search in browser · selection unchanged",
                                o.source
                            );
                            return Ok(());
                        }
                        rows[pos].change(db, Pick::new(o.clone()))?;
                        mode = Mode::Browse;
                    } else if matches!(key, Key::Esc | Key::Char('q')) {
                        mode = Mode::Browse
                    }
                    return Ok(());
                }
                Mode::Amount(input) => {
                    match key {
                        Key::Esc => mode = Mode::Browse,
                        Key::Backspace => {
                            input.pop();
                        }
                        Key::Char(c) if (c.is_ascii_digit() || c == '.') && input.len() < 12 => {
                            input.push(c)
                        }
                        Key::Enter => {
                            let mut p = rows[pos].pick.clone();
                            let info = prices.get(&p.key()).context("Price unavailable")?;
                            let min = info.cents.context("Price unavailable")?;
                            p.amount = if input.is_empty() {
                                None
                            } else {
                                Some(
                                    bandcamp::amount(input)
                                        .filter(|n| *n >= min)
                                        .context("Enter a valid amount at or above the minimum")?,
                                )
                            };
                            p.currency = info.currency.clone();
                            rows[pos].change(db, p)?;
                            mode = Mode::Browse;
                        }
                        _ => {}
                    }
                    return Ok(());
                }
                Mode::Browse => {}
            }
            if navigate(key, &mut state) {
                return Ok(());
            }
            match key {
                Key::Char('d') => {
                    downloads_only = !downloads_only;
                    jump = true;
                    dirty = true;
                    state.select_first();
                }
                Key::Char('p') => {
                    message = job.toggle_pause(db)?;
                    dirty = true;
                }
                Key::Char('X') => {
                    ensure!(!preview, "Preview · reopen live to cancel");
                    let ids = Scheduler::outstanding(db)?;
                    ensure!(!ids.is_empty(), "No pending downloads");
                    mode = Mode::Cancel(ids, ListState::default().with_selected(Some(0)));
                }
                Key::Char('C' | 'B' | 'b' | 'c' | 'n' | 'a' | '$' | 'o') | Key::Enter
                    if downloads_only =>
                {
                    message = "d for all sources".into()
                }
                Key::Char('C') => {
                    ensure!(!preview, "Preview only · reopen live to reset approvals");
                    let targets = batch::reset_candidates(&rows);
                    ensure!(!targets.is_empty(), "No outstanding Bandcamp approvals");
                    mode = Mode::Reset(targets, ListState::default().with_selected(Some(0)));
                }
                Key::Char('B' | 'b') => {
                    if key == Key::Char('b') {
                        plan.only_bandcamp()
                    }
                    ensure!(!preview, "Preview only · reopen live to approve");
                    if key == Key::Char('b') && plan.work.is_empty() {
                        launch_cart = true;
                        return Ok(());
                    }
                    ensure!(!plan.work.is_empty(), "Choose some entries first");
                    ensure!(
                        !plan.work.iter().any(|e| e
                            .pick
                            .bc()
                            .is_some_and(|u| !prices.contains_key(&u))
                            && (lookup.work.is_some()
                                || !lookup.attempted.contains(&e.pick.key()))),
                        "Checking for albums · try B again in a moment"
                    );
                    mode = Mode::Confirm(plan, ListState::default().with_selected(Some(0)));
                }
                Key::Char('c') => {
                    ensure!(!preview, "Preview · cart disabled");
                    clipboard(&batch::cart(&batch::entries(db)?, &prices)?)?;
                    message = "Copied · paste into the Magpie Cart extension for Arc".into();
                }
                Key::Char('n') => {
                    ensure!(!preview, "Preview · use o to inspect a page");
                    let i = rows
                        .iter()
                        .position(|e| e.state == "browser")
                        .context("No unopened pages · B to approve selections")?;
                    state.select(Some(i));
                    message = open_page(db, &mut rows[i], preview)?;
                }
                _ if !rows.is_empty() => {
                    let e = &mut rows[pos];
                    match key {
                        Key::Char(' ' | 'x') => {
                            if matches!(e.state.as_str(), "running" | "queued") {
                                message = job.cancel(db, &HashSet::from([e.id()]))?;
                            } else if key == Key::Char('x') {
                                e.skip(db)?
                            } else {
                                e.toggle(db)?
                            }
                            dirty = true;
                        }
                        Key::Enter => {
                            ensure!(!e.locked(), "Already queued or saved");
                            let opts = choices(&e.req);
                            let mut which = ListState::default();
                            which.select(Some(
                                opts.iter()
                                    .position(|c| Some(c) == e.pick.choice.as_ref())
                                    .unwrap_or_default(),
                            ));
                            mode = Mode::Choose(opts, which);
                        }
                        Key::Char('a') => {
                            if e.pick.track.is_none()
                                && let Some(track) = e.pick.choice.clone().filter(Choice::soulseek)
                            {
                                select_album(term, db, home, job, e, &track)?;
                            } else {
                                switch_release(e, db, &prices)?;
                            }
                        }
                        Key::Char('$') => {
                            ensure!(
                                prices.get(&e.pick.key()).and_then(|i| i.cents).is_some(),
                                "Wait for a Bandcamp quote or set the amount in browser"
                            );
                            mode = Mode::Amount(String::new());
                        }
                        Key::Char('o') => message = open_page(db, e, preview)?,
                        Key::Char('r')
                            if matches!(e.state.as_str(), "failed" | "skip")
                                && e.pick.fetch().is_some() =>
                        {
                            ensure!(!preview, "Preview · reopen live to retry");
                            mode = Mode::Retry;
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
            Ok(())
        })();
        if let Err(err) = result {
            message = err.to_string();
            continue;
        }
        // A pause, cancellation or retry must never rewrite the extension cart.
        if !preview
            && (launch_cart
                || (cart_edit
                    && db.0.total_changes() != before
                    && !matches!(key, Key::Char('p' | 'X'))))
        {
            match batch::export(db, home) {
                Ok(n) if launch_cart => message = open_cart(n),
                Ok(_) => {}
                Err(e) => message = format!("Cart export failed · {e} · c copies cart"),
            }
        }
        if matches!(key, Key::Esc | Key::Char('q')) && matches!(mode, Mode::Browse) && was_browsing
        {
            if key == Key::Char('q') {
                return Ok(None);
            }
            if downloads_only {
                jump = true;
                downloads_only = false;
                dirty = true;
                state.select_first();
                continue;
            }
            return Ok(Some(format!("{pending} pending · B to review batch")));
        }
    }
}
