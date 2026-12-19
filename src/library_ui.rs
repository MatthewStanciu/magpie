use crate::{
    library::{Library, View},
    sources::plain,
};
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode as Key, KeyEventKind, KeyModifiers};
use ratatui::{
    DefaultTerminal,
    prelude::*,
    widgets::{List, ListState, Paragraph, Wrap},
};
use std::{path::Path, process::Command};

// Bandcamp filenames often put a long release name between artist and track.
fn row_name(path: &Path, width: usize) -> String {
    let name = plain(&path.file_name().unwrap_or_default().to_string_lossy());
    if Line::raw(&name).width() > width
        && let Some((artist, rest)) = name.split_once(" - ")
        && let Some((_, track)) = rest.rsplit_once(" - ")
    {
        return format!("{artist} … {track}");
    }
    name
}

fn description(v: View, collection_only: bool) -> &'static str {
    match v {
        View::Unimported => "No matching file in Collection",
        View::Unlisted => "In Collection, no regular playlist",
        View::Elsewhere => "In other playlists only",
        View::Moved => "Possible moves · verify before relocating",
        View::Filed if collection_only => "In Rekordbox Collection",
        View::Filed => "In the target playlist",
    }
}

pub fn show(
    term: &mut DefaultTerminal,
    home: &Path,
    target: &str,
    lib: Library,
    view: View,
) -> Result<()> {
    with_tick(term, home, target, lib, view, || None)
}

pub fn with_tick(
    term: &mut DefaultTerminal,
    home: &Path,
    target: &str,
    mut lib: Library,
    mut view: View,
    mut tick: impl FnMut() -> Option<String>,
) -> Result<()> {
    let mut state = ListState::default();
    let mut filter = String::new();
    let mut searching = false;
    let mut message = None;
    loop {
        if let Some(m) = tick() {
            message = Some(m)
        }
        let query = filter.to_lowercase();
        let rows: Vec<_> = lib
            .files
            .iter()
            .filter(|file| {
                file.status == view
                    && (query.is_empty()
                        || file.path.to_string_lossy().to_lowercase().contains(&query))
            })
            .collect();
        let pos = state
            .selected()
            .unwrap_or(0)
            .min(rows.len().saturating_sub(1));
        state.select(Some(pos));
        let current = rows.get(pos);
        term.draw(|f| {
            let [header, body, detail, footer] = Layout::vertical([
                Constraint::Length(4),
                Constraint::Min(1),
                Constraint::Length(5),
                Constraint::Length(2),
            ])
            .margin(1)
            .areas(f.area());
            let tabs = lib.views().iter().map(|&v| {
                let text = format!(" {} {} ", v.name(), lib.count(v));
                if v == view {
                    text.black().on_light_cyan().bold()
                } else {
                    text.gray()
                }
            });
            let title = format!("   {} files   →   {}", lib.files.len(), plain(&lib.target));
            let sub = if let Some(ref msg) = message {
                Span::styled(msg, Color::LightRed)
            } else if searching || !filter.is_empty() {
                format!(
                    "/{}{}   {} matches",
                    filter,
                    if searching { "▏" } else { "" },
                    rows.len()
                )
                .light_yellow()
            } else {
                description(view, lib.collection_only).gray()
            };
            f.render_widget(
                Paragraph::new(vec![
                    Line::from(vec!["MAGPIE / LIBRARY".light_cyan().bold(), title.into()]),
                    Line::from(tabs.collect::<Vec<_>>()),
                    Line::from(sub),
                ]),
                header,
            );
            if let Some(item) = current {
                let list = List::new(rows.iter().map(|v| {
                    let name = row_name(&v.path, body.width.saturating_sub(14) as usize);
                    Line::from(vec![
                        format!("{}  ", v.date.format("%Y-%m-%d")).light_blue(),
                        name.into(),
                    ])
                }))
                .highlight_symbol("▸ ")
                .highlight_style(Style::default().bg(Color::DarkGray).bold());
                f.render_stateful_widget(list, body, &mut state);
                let relative = item.path.strip_prefix(home).unwrap_or(&item.path);
                let mut info = vec![Line::from(
                    format!(
                        "{}/{}  {}",
                        pos + 1,
                        rows.len(),
                        plain(&relative.to_string_lossy())
                    )
                    .light_cyan(),
                )];
                if let Some(old) = &item.old_path {
                    info.push(Line::from(
                        format!("Old path  {}", plain(&old.to_string_lossy())).light_yellow(),
                    ));
                }
                if !item.playlists.is_empty() {
                    info.push(Line::from(format!(
                        "Playlists  {}",
                        item.playlists
                            .iter()
                            .map(|p| plain(p))
                            .collect::<Vec<_>>()
                            .join(" · ")
                    )));
                }
                f.render_widget(Paragraph::new(info).wrap(Wrap { trim: true }), detail);
            } else {
                f.render_widget(Paragraph::new("No files in this view."), body);
            }
            f.render_widget(
                Paragraph::new(if searching {
                    "Enter apply   Esc clear"
                } else {
                    "j/k move   Tab group   / search   f Finder   r rescan   q back"
                })
                .wrap(Wrap { trim: true }),
                footer,
            );
        })?;
        if !event::poll(std::time::Duration::from_millis(250))? {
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
        message = None;
        if searching {
            match key.code {
                Key::Esc => {
                    searching = false;
                    filter.clear();
                }
                Key::Enter => searching = false,
                Key::Backspace => {
                    filter.pop();
                }
                Key::Char(c) if !c.is_control() => filter.push(c),
                _ => {}
            }
            state.select_first();
            continue;
        }
        match key.code {
            Key::Esc if !filter.is_empty() => {
                filter.clear();
                state.select_first();
            }
            Key::Esc | Key::Char('q') => break,
            Key::Char('/') => {
                searching = true;
                filter.clear();
            }
            Key::Char('j') | Key::Down => state.select_next(),
            Key::Char('k') | Key::Up => state.select_previous(),
            Key::Char('g') | Key::Home => state.select_first(),
            Key::Char('G') | Key::End => state.select_last(),
            Key::Tab | Key::Right | Key::BackTab | Key::Left => {
                let tabs = lib.views();
                let idx = tabs.iter().position(|v| *v == view).unwrap();
                let step = if matches!(key.code, Key::Left | Key::BackTab) {
                    tabs.len() - 1
                } else {
                    1
                };
                view = tabs[(idx + step) % tabs.len()];
                state.select_first();
            }
            Key::Char('f') | Key::Enter => {
                if let Some(item) = current
                    && !Command::new("open")
                        .arg("-R")
                        .arg(&item.path)
                        .status()
                        .is_ok_and(|s| s.success())
                {
                    message = Some("Could not reveal file in Finder".to_owned());
                }
            }
            Key::Char('r') => match Library::scan(home, target) {
                Ok(new) => {
                    lib = new;
                    state.select_first();
                }
                Err(err) => message = Some(format!("Scan failed · previous results · {err:#}")),
            },
            _ => {}
        }
    }
    Ok(())
}
