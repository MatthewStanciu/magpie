use crate::inbox::{Inbox, Item};
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode as Key, KeyEventKind, KeyModifiers};
use ratatui::{
    prelude::*,
    widgets::{List, ListState, Paragraph, Wrap},
};
use std::process::Command;

pub fn run(db: &Inbox, notice: &str, home: &std::path::Path) -> Result<()> {
    let items = db.items()?;
    ratatui::run(|terminal| {
        let mut state = ListState::default().with_selected(Some(0));
        let mut status = notice.to_owned();
        loop {
            let selected = state
                .selected()
                .unwrap_or(0)
                .min(items.len().saturating_sub(1));
            state.select(Some(selected));
            let current = items.get(selected);
            terminal.draw(|f| {
                let [header, body, detail, keys] = Layout::vertical([
                    Constraint::Length(3),
                    Constraint::Min(1),
                    Constraint::Length(4),
                    Constraint::Length(2),
                ])
                .margin(1)
                .areas(f.area());
                f.render_widget(
                    Paragraph::new(vec![
                        Line::from(vec![
                            "MAGPIE   ".light_cyan().bold(),
                            format!(" Inbox {} ", items.len())
                                .black()
                                .on_light_cyan()
                                .bold(),
                        ]),
                        Line::from(status.as_str().dark_gray()),
                    ]),
                    header,
                );
                if let Some(Item { title, url, .. }) = current {
                    let rows = items.iter().map(|v| {
                        let color = if v.shared {
                            Color::LightYellow
                        } else {
                            Color::LightBlue
                        };
                        Line::from(vec![
                            format!("{:<8}", v.source()).fg(color),
                            v.title.as_str().into(),
                        ])
                    });
                    let list = List::new(rows)
                        .highlight_symbol("▸ ")
                        .highlight_style(Style::new().bg(Color::DarkGray).fg(Color::White).bold());
                    f.render_stateful_widget(list, body, &mut state);
                    f.render_widget(
                        Paragraph::new(vec![
                            Line::from(
                                format!("{} / {}   {}", selected + 1, items.len(), title).bold(),
                            ),
                            Line::from(url.as_str().light_cyan()),
                        ])
                        .wrap(Wrap { trim: true }),
                        detail,
                    );
                } else {
                    f.render_widget(
                        Paragraph::new(
                            "Inbox empty. Run magpie sync or add a link with magpie add.",
                        ),
                        body,
                    );
                }
                f.render_widget(
                    Paragraph::new("j/k move   o open   l library   q quit")
                        .wrap(Wrap { trim: true }),
                    keys,
                );
            })?;
            let Event::Key(key) = event::read()? else {
                continue;
            };
            if key.kind == KeyEventKind::Release {
                continue;
            }
            match key.code {
                Key::Char('q') | Key::Esc => break,
                Key::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => break,
                Key::Char('j') | Key::Down => state.select_next(),
                Key::Char('k') | Key::Up => state.select_previous(),
                Key::Char('g') | Key::Home => state.select_first(),
                Key::Char('G') | Key::End => state.select_last(),
                Key::Char('l') => {
                    use crate::library::{Library, TARGET, View};
                    match Library::scan(home, TARGET) {
                        Ok(lib) => {
                            crate::library_ui::show(terminal, home, TARGET, lib, View::Unimported)?
                        }
                        Err(e) => status = format!("Library error · {e:#}"),
                    }
                }
                Key::Char('o') | Key::Enter => {
                    if let Some(item) = current
                        && !Command::new("open")
                            .arg(&item.url)
                            .status()
                            .is_ok_and(|s| s.success())
                    {
                        status = "Could not open link".into();
                    }
                }
                _ => {}
            }
        }
        Ok(())
    })
}
