mod acquire;
mod archive;
mod backups;
mod bandcamp;
mod batch;
mod batch_ui;
mod catalog;
mod config;
mod dashboard;
mod discovery;
mod downloads;
mod filing;
mod inbox;
mod library;
mod library_ui;
mod meter;
mod offers_ui;
mod peer_album;
mod queue;
mod remote;
mod session;
mod share;
mod shop;
mod sources;
mod transfers;
mod ui;

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use inbox::{Inbox, Link};
use rusqlite::Connection;
use std::{
    env, fs,
    io::{self, IsTerminal},
    path::PathBuf,
};

#[derive(Parser)]
#[command(version, about)]
struct Args {
    /// Watch and look up offers without moving music or writing to Rekordbox
    #[arg(long)]
    preview: bool,
    /// Directory with one shared URL per .txt file
    #[arg(long, global = true)]
    shortcuts: Option<PathBuf>,
    /// Local SQLite file
    #[arg(long, global = true)]
    db: Option<PathBuf>,
    #[command(subcommand)]
    action: Option<Action>,
}

#[derive(Subcommand)]
enum Action {
    /// Set up your music folders, playlist series and optional services
    Setup {
        /// Show current settings without editing them
        #[arg(long)]
        show: bool,
    },
    /// Inspect backup retention, protect restore points or prune expired sets
    Backups {
        #[command(subcommand)]
        action: Option<backups::Action>,
    },
    /// Publish new and updated audio from dj and albums on Soulseek via sky
    Share {
        /// Compare the two folders with sky without uploading
        #[arg(long)]
        dry_run: bool,
        /// Show how much is verified on sky and the remaining disk space
        #[arg(long, conflicts_with = "dry_run")]
        status: bool,
        /// Review music on sky with no corresponding local path (no upload)
        #[arg(long, conflicts_with = "status")]
        reconcile: bool,
        /// Interactively choose and confirm remote removals
        #[arg(long, requires = "reconcile", conflicts_with = "dry_run")]
        apply: bool,
    },
    /// Forward sky's private slskd dashboard and file service until Ctrl-C
    Sky {
        /// Copy the dashboard password for user magpie to the macOS clipboard
        #[arg(long)]
        copy_password: bool,
    },
    /// Refresh the local inventory and review queue, without changing Rekordbox
    Prepare,
    /// Print cached outstanding items (no network or Rekordbox writes)
    Queue,
    /// List Bandcamp candidates and check current prices without starting downloads
    Cart {
        /// Stage reviewed Bandcamp candidates as ID=amount in listing currency and emit cart JSON
        #[arg(long,num_args=1..)]
        stage: Vec<String>,
        /// Refresh the extension's list from approved pages
        #[arg(long, conflicts_with = "stage")]
        export: bool,
        /// Return outstanding Bandcamp approvals to Include and clear the extension list
        #[arg(long, conflicts_with_all = ["stage", "export"])]
        reset: bool,
    },
    /// Check local music against the Rekordbox collection and playlists
    Library {
        /// Start on this group
        #[arg(long, value_enum, default_value = "unimported")]
        view: library::View,
        /// Check a playlist ID, name or path instead of the configured destination
        #[arg(long,default_value = library::TARGET)]
        playlist: String,
        /// Print this group instead of opening the terminal interface
        #[arg(long)]
        list: bool,
        /// Output the full scan as JSON
        #[arg(long, conflicts_with_all=["list","view"])]
        json: bool,
    },
    /// Refresh shared links and the newest 50 public likes. On later syncs,
    /// keep looking back until a saved like appears or the list ends.
    Sync {
        /// Only check the latest N public likes, even if some were seen before
        #[arg(long, conflicts_with_all = ["all", "local"])]
        limit: Option<std::num::NonZeroUsize>,
        /// Load up to 50 more public likes you haven't saved yet
        #[arg(long, conflicts_with_all = ["all", "local", "limit"])]
        older: bool,
        /// Backfill all public likes
        #[arg(long, conflicts_with = "local")]
        all: bool,
        /// Only read Shortcut files
        #[arg(long)]
        local: bool,
    },
    /// Review saved discoveries offline
    Inbox,
    /// Print saved discoveries
    List,
    /// Save a shared URL
    Add { url: String },
}

fn sync(db: &mut Inbox, dir: &std::path::Path, mode: Option<sources::LikeMode>) -> Result<String> {
    let mut summary = vec![];
    let mut errors = vec![];
    match sources::shortcuts(dir) {
        Ok((links, issues)) => {
            let n = db.save(&links)?;
            summary.push(format!("{n} new shared"));
            errors.extend(issues);
        }
        Err(err) => errors.push(format!("Shortcuts: {err}")),
    }
    if let Some(mode) = mode {
        if let Some(profile) = config::get().soundcloud.as_deref() {
            eprintln!("Checking @{profile}’s public likes…");
            match sources::sync_likes(db, profile, mode) {
                Ok(report) => {
                    let hint = if report.exhausted {
                        "End of public likes"
                    } else {
                        "Load more with magpie sync --older"
                    };
                    summary.push(format!("SoundCloud · {} · {hint}", report.summary()));
                }
                Err(err) => errors.push(format!("SoundCloud: {err:#}")),
            }
        } else {
            summary.push("SoundCloud is off. Run magpie setup to connect a profile.".into());
        }
    }
    let message = summary.join(" · ");
    ensure!(errors.is_empty(), "{message}  {}", errors.join(" | "));
    Ok(message)
}

fn main() -> Result<()> {
    let mut args = Args::parse();
    let home = PathBuf::from(env::var_os("HOME").context("HOME missing")?);
    if let Some(Action::Backups { action }) = args.action {
        return backups::run(action, args.preview);
    }
    let interactive = io::stdin().is_terminal() && io::stdout().is_terminal();
    match config::initialize(&home, args.action.as_ref(), interactive)? {
        config::Startup::Exit => return Ok(()),
        config::Startup::Preview => args.preview = true,
        config::Startup::Run => {}
    }
    if let Some(Action::Share {
        dry_run,
        status,
        reconcile,
        apply,
    }) = args.action
    {
        if reconcile {
            ensure!(!apply || !args.preview, "Preview only");
            return share::reconcile(&home, apply);
        }
        return share::run(&home, dry_run || args.preview, status);
    }
    if let Some(Action::Sky { copy_password }) = args.action {
        use std::os::unix::process::CommandExt;
        use std::process::Command;
        let host = share::host()?;
        if copy_password {
            use std::io::Write;
            let password = fs::read_to_string(
                home.join("Library/Application Support/Magpie/sky/web-password"),
            )?;
            let mut pbcopy = Command::new("/usr/bin/pbcopy")
                .stdin(std::process::Stdio::piped())
                .spawn()?;
            pbcopy
                .stdin
                .take()
                .context("No clipboard input")?
                .write_all(password.trim_end().as_bytes())?;
            ensure!(pbcopy.wait()?.success(), "Could not copy password");
            eprintln!("Dashboard password copied for user magpie");
        }
        eprintln!("Connecting to sky · http://127.0.0.1:15030 · Ctrl-C closes the tunnel");
        return Err(Command::new("/usr/bin/ssh")
            .args([
                "-NT",
                "-o",
                "BatchMode=yes",
                "-o",
                "StrictHostKeyChecking=yes",
                "-o",
                "ConnectTimeout=10",
                "-o",
                "ExitOnForwardFailure=yes",
                "-o",
                "ServerAliveInterval=30",
                "-o",
                "ServerAliveCountMax=3",
                "-L",
                "127.0.0.1:15030:172.19.0.2:5030",
                "-L",
                "127.0.0.1:15031:172.19.0.3:8080",
                host,
            ])
            .exec()
            .into());
    }
    if let Some(Action::Library {
        view,
        ref playlist,
        list,
        json,
    }) = args.action
    {
        let library = library::Library::scan(&home, playlist)?;
        ensure!(
            json || library.views().contains(&view),
            "Use --playlist NAME to check playlist membership"
        );
        if json {
            serde_json::to_writer(io::stdout().lock(), &library)?;
        } else if list || !interactive {
            use std::io::Write;
            let mut out = io::stdout().lock();
            eprintln!("{} files · {}", library.files.len(), library.target);
            for &v in library.views() {
                eprint!("{} {}  ", library.count(v), v.name());
            }
            eprintln!();
            for file in library.files.iter().filter(|f| f.status == view) {
                if let Err(e) = writeln!(
                    out,
                    "{}\t{}",
                    file.date.format("%F"),
                    sources::plain(&file.path.to_string_lossy())
                ) {
                    if e.kind() == io::ErrorKind::BrokenPipe {
                        break;
                    }
                    return Err(e.into());
                }
            }
        } else {
            ratatui::run(|term| library_ui::show(term, &home, playlist, library, view))?;
        }
        return Ok(());
    }
    let path = args
        .db
        .unwrap_or_else(|| home.join("Library/Application Support/Magpie/library.sqlite"));
    let dir = args.shortcuts.unwrap_or_else(|| {
        home.join("Library/Mobile Documents/iCloud~is~workflow~my~workflows/Documents/Magpie")
    });
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut db = Inbox::init(
        Connection::open(&path).with_context(|| format!("opening {}", path.display()))?,
    )?;
    let notice = "Offline · saved inbox".to_string();
    match args.action {
        Some(Action::Cart {
            stage,
            export,
            reset,
        }) => {
            if reset {
                let n = batch::reset_bandcamp(&db, &home, args.preview, None)?;
                println!(
                    "{n} Bandcamp entries returned to Include. Selections and prices kept. Website cart unchanged."
                );
                return Ok(());
            }
            if export {
                ensure!(!args.preview, "Preview · export disabled");
                println!(
                    "{} Bandcamp pages · Arc → Extensions → Magpie Cart",
                    batch::export(&db, &home)?
                );
                return Ok(());
            }
            if stage.is_empty() {
                return batch::inspect(&db);
            }
            ensure!(!args.preview, "Preview · staging disabled");
            println!("{}", batch::stage(&db, &stage)?);
            return Ok(());
        }
        Some(Action::Add { url }) => {
            let n = db.save(&[Link::parse(&url)?])?;
            println!(
                "{}",
                if n == 1 {
                    "Saved to Magpie"
                } else {
                    "Already in Magpie"
                }
            );
            return Ok(());
        }
        Some(Action::Sync {
            all,
            local,
            limit,
            older,
        }) => {
            use sources::LikeMode;
            let mode = if local {
                None
            } else if older {
                Some(LikeMode::Older)
            } else if all {
                Some(LikeMode::All)
            } else if let Some(n) = limit {
                Some(LikeMode::Latest(n.get()))
            } else {
                Some(LikeMode::Recent)
            };
            println!("{}", sync(&mut db, &dir, mode)?);
            return Ok(());
        }
        None if interactive => {
            return session::run(&db, &path, &home, &dir, args.preview);
        }
        Some(Action::Prepare | Action::Queue) | None => {
            if matches!(args.action, Some(Action::Prepare)) {
                catalog::scan(&mut db, &home)?;
            }
            let mut out = std::io::stdout().lock();
            use std::io::Write;
            for r in queue::snapshot(&db)?
                .into_iter()
                .filter(|r| matches!(r.group, queue::Group::Need | queue::Group::Downloaded))
            {
                if let Err(e) = writeln!(
                    out,
                    "{:?}\t{}\t{}",
                    r.group,
                    r.status(),
                    sources::plain(&format!(
                        "{}{}",
                        r.label(),
                        r.hint
                            .as_ref()
                            .map(|h| format!(" · {}", h.describe()))
                            .unwrap_or_default()
                    ))
                ) {
                    if e.kind() == io::ErrorKind::BrokenPipe {
                        break;
                    }
                    return Err(e.into());
                }
            }
            return Ok(());
        }
        _ => {}
    }
    if !matches!(args.action, Some(Action::List)) && interactive {
        ui::run(&db, &notice, &home)
    } else {
        if args.action.is_none() {
            eprintln!("{notice}");
        }
        for item in db.items()? {
            println!("Inbox\t{}\t{}\t{}", item.source(), item.title, item.url);
        }
        Ok(())
    }
}
