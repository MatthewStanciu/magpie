//! Retain Rekord Ripper snapshots as units, including WAL, XML and undo notes.
use anyhow::{Context, Result, ensure};
use chrono::{Local, NaiveDateTime, TimeZone, Utc};
use clap::Subcommand;
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Subcommand)]
pub enum Action {
    /// Make a protected restore point while Rekordbox is closed
    Create { label: String },
    /// Protect an existing set from retention cleanup
    Pin { id: String, label: String },
    /// Return a manual point to normal retention
    Unpin { id: String },
    /// Preview retention cleanup. Supply --apply to move expired sets to Trash
    Prune {
        #[arg(long)]
        apply: bool,
    },
}

const RECENT: usize = 10;
const DAILY: usize = 14;
#[derive(Default)]
struct Set {
    id: String,
    files: Vec<PathBuf>,
    bytes: u64,
    db: bool,
    protected: Option<String>,
    reason: &'static str,
}
fn marker(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("magpie.{id}.pin"))
}
fn inventory(dir: &Path) -> Result<Vec<Set>> {
    let re = regex::Regex::new(
        r"^(?:master\.db(?:-shm|-wal)?|masterPlaylists6\.xml)\.([0-9]{8}T[0-9]{9}Z(?:-[0-9]+)?)\.bak$|^master\.db\.([0-9]{8}T[0-9]{9}Z(?:-[0-9]+)?)\.bak\.(?:[0-9]+\.inserted|playlist)\.json$",
    )?;
    let mut sets = BTreeMap::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(c) = re.captures(&name) else {
            continue;
        };
        let id = c.get(1).or_else(|| c.get(2)).unwrap().as_str();
        let (stamp, n) = id.split_once('-').unwrap_or((id, "0"));
        let Ok(date) = NaiveDateTime::parse_from_str(stamp, "%Y%m%dT%H%M%S%3fZ") else {
            continue;
        };
        let key = (date, n.parse::<u64>()?);
        let s = sets.entry(key).or_insert_with(|| Set {
            id: id.to_owned(),
            ..Default::default()
        });
        ensure!(s.id == id, "Conflicting backup IDs");
        let m = fs::symlink_metadata(entry.path())?;
        ensure!(m.is_file(), "Unexpected backup entry {}", name);
        s.db |= name == format!("master.db.{id}.bak") && m.len() > 0;
        s.files.push(entry.path());
        s.bytes += m.len();
    }
    let mut days = HashSet::new();
    let mut normal = 0;
    let mut out = vec![];
    for ((when, _), mut s) in sets.into_iter().rev() {
        if !s.db {
            continue;
        }
        let pin = marker(dir, &s.id);
        if pin.try_exists()? {
            ensure!(fs::symlink_metadata(&pin)?.is_file(), "Invalid pin");
            s.protected = Some(fs::read_to_string(pin)?);
            s.reason = "manual";
        } else {
            let day = Utc
                .from_utc_datetime(&when)
                .with_timezone(&Local)
                .date_naive();
            let daily = days.insert(day) && days.len() <= DAILY;
            s.reason = if normal < RECENT {
                "recent"
            } else if daily {
                "daily"
            } else {
                "expired"
            };
            normal += 1;
        }
        out.push(s);
    }
    Ok(out)
}

fn pin(dir: &Path, id: &str, label: &str) -> Result<()> {
    use std::io::Write;
    ensure!(
        !label.trim().is_empty() && !label.chars().any(char::is_control),
        "Give the restore point a name"
    );
    File::create_new(marker(dir, id))?.write_all(label.trim().as_bytes())?;
    Ok(())
}

fn prune(dir: &Path, sets: &[Set]) -> Result<()> {
    let old: Vec<_> = sets.iter().filter(|s| s.reason == "expired").collect();
    if old.is_empty() {
        return Ok(());
    }
    // Persist before adding any files: even a crash must leave a recoverable group.
    let group = tempfile::Builder::new()
        .prefix("Rekord Ripper backups - ")
        .tempdir_in(dir)?
        .keep();
    let mut moved = Vec::new();
    let result = (|| -> Result<()> {
        for set in &old {
            ensure!(
                !marker(dir, &set.id).try_exists()?,
                "Backup pinned during review"
            );
            for src in &set.files {
                let dst = group.join(src.file_name().unwrap());
                ensure!(
                    fs::symlink_metadata(src)?.is_file() && !dst.try_exists()?,
                    "Backup changed"
                );
                fs::rename(src, &dst)?;
                moved.push((src, dst));
            }
        }
        ensure!(
            Command::new("/usr/bin/trash")
                .arg(&group)
                .status()?
                .success()
                && !group.try_exists()?,
            "Could not move backup group to Trash"
        );
        Ok(())
    })();
    if result.is_err() && group.exists() {
        for (src, dst) in moved.into_iter().rev() {
            if !src.try_exists()? {
                fs::rename(dst, src)?
            }
        }
        fs::remove_dir(group)?;
    }
    result
}
fn lock(dir: &Path) -> Result<File> {
    fs::create_dir_all(dir)?;
    ensure!(
        fs::symlink_metadata(dir)?.is_dir(),
        "Check backup directory"
    );
    let f = File::open(dir)?;
    f.try_lock().context("Another backup operation is active")?;
    Ok(f)
}
pub fn maintain() -> Result<()> {
    let dir = rekord_ripper::paths::backup_dir()?;
    let _guard = lock(&dir)?;
    prune(&dir, &inventory(&dir)?)
}
pub fn run(action: Option<Action>, preview: bool) -> Result<()> {
    let dir = rekord_ripper::paths::backup_dir()?;
    let _guard = lock(&dir)?;
    let sets = inventory(&dir)?;
    if preview {
        ensure!(
            matches!(action, None | Some(Action::Prune { apply: false })),
            "Preview only"
        )
    }
    let check = |id: &str| -> Result<()> {
        ensure!(
            sets.iter().any(|s| s.id == id),
            "Unknown backup ID. Run magpie backups"
        );
        Ok(())
    };
    match action {
        Some(Action::Create { label }) => {
            ensure!(
                !label.trim().is_empty() && !label.chars().any(char::is_control),
                "Invalid label"
            );
            crate::filing::guard()?;
            let db = rekord_ripper::db::MasterDb::open()?;
            crate::filing::guard()?;
            let path = db.backup()?;
            let id = path
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .trim_start_matches("master.db.")
                .trim_end_matches(".bak");
            pin(&dir, id, &label)?;
            println!("Protected {id} · {label}");
        }
        Some(Action::Pin { id, label }) => {
            check(&id)?;
            pin(&dir, &id, &label)?;
            println!("Protected {id}")
        }
        Some(Action::Unpin { id }) => {
            check(&id)?;
            fs::remove_file(marker(&dir, &id))?;
            println!("Unpinned {id}")
        }
        other => {
            let mut count = 0;
            let mut bytes = 0;
            for s in &sets {
                if s.reason == "expired" {
                    count += 1;
                    bytes += s.bytes
                } else if other.is_some() {
                    continue;
                }
                println!(
                    "{:<24} {:7.1} MB  {:8} {}",
                    s.id,
                    s.bytes as f64 / 1e6,
                    s.reason,
                    s.protected.as_deref().unwrap_or("")
                );
            }
            println!(
                "{} sets · {:.2} GB · keep {RECENT} recent + newest per last {DAILY} backup days + manual",
                sets.len(),
                sets.iter().map(|s| s.bytes).sum::<u64>() as f64 / 1e9
            );
            if matches!(other, Some(Action::Prune { apply: true })) {
                prune(&dir, &sets)?;
                println!("{count} sets moved to Trash · {bytes} bytes")
            } else {
                println!("{count} expired · {bytes} bytes · magpie backups prune --apply to trash")
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keep_sets_and_manual_points() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        for day in 1..=17 {
            for n in 0..12 {
                let id = format!("202610{day:02}T120000000Z-{n}");
                for file in [
                    format!("master.db.{id}.bak"),
                    format!("master.db-shm.{id}.bak"),
                    format!("master.db-wal.{id}.bak"),
                    format!("masterPlaylists6.xml.{id}.bak"),
                    format!("master.db.{id}.bak.42.inserted.json"),
                    format!("master.db.{id}.bak.playlist.json"),
                ] {
                    fs::write(dir.join(file), "x")?;
                }
            }
        }
        pin(dir, "20261001T120000000Z-1", "before edit")?;
        fs::write(dir.join("master.db.20261001T120000000Z-1.bak.other"), "x")?;
        fs::write(dir.join("master.db-wal.20260901T120000000Z.bak"), "x")?;
        let s = inventory(dir)?;
        assert_eq!(s.len(), 204);
        assert!(s[0].id.ends_with("-11"));
        assert!(s.iter().all(|x| x.files.len() == 6));
        for (reason, n) in [("recent", 10), ("manual", 1), ("daily", 13)] {
            assert_eq!(s.iter().filter(|x| x.reason == reason).count(), n)
        }
        assert_eq!(
            s.iter()
                .find(|x| x.reason == "manual")
                .unwrap()
                .protected
                .as_deref(),
            Some("before edit")
        );
        Ok(())
    }
}
