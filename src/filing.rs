//! The only module allowed to change a Rekordbox library. Use Rekord Ripper's
//! preflight, schema checks, row planning, backups, undo notes and XML updates.
use anyhow::{Context, Result, ensure};
use rekord_ripper::{
    audio,
    db::{self, MasterDb},
    import,
    playlist_edit::{self as edit, Edit},
    playlists::{self, PlaylistNode},
};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const CAP: usize = 1000;
const PREFIX: &str = match option_env!("MAGPIE_PLAYLIST_PREFIX") {
    Some(prefix) => prefix,
    None => "all ",
};

pub fn number(name: &str) -> Option<u32> {
    static LOWER: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| PREFIX.to_lowercase());
    name.trim()
        .to_lowercase()
        .strip_prefix(LOWER.as_str())?
        .parse()
        .ok()
        .filter(|n| *n > 0)
}

fn series(db: &MasterDb) -> Result<BTreeMap<u32, PlaylistNode>> {
    let mut lists = BTreeMap::new();
    for n in playlists::tree(db)? {
        if n.parent.is_none()
            && let Some(i) = number(&n.name)
        {
            ensure!(!n.folder && !n.smart, "{} isn't a regular playlist", n.name);
            ensure!(lists.insert(i, n).is_none(), "Ambiguous {PREFIX}{i}");
        }
    }
    ensure!(!lists.is_empty(), "No top-level {PREFIX}N playlist found");
    Ok(lists)
}

pub fn latest(db: &MasterDb) -> Result<(u32, PlaylistNode)> {
    series(db)?.pop_last().context("No numbered playlist")
}

pub(crate) fn guard() -> Result<()> {
    db::safety_preflight(Default::default())?;
    let result = Command::new("/usr/bin/pgrep")
        .args(["-ix", "rekordbox"])
        .output()?;
    ensure!(
        result.status.code() == Some(1) && result.stderr.is_empty(),
        "Close Rekordbox before importing. Could not confirm it is closed."
    );
    Ok(())
}

fn write_edit(db: &MasterDb, change: Edit) -> Result<()> {
    guard()?;
    let backup = db.backup()?;
    guard()?;
    let plan = edit::apply(db, &change)?;
    ensure!(!plan.is_noop(), "Playlist did not change");
    edit::write_note(&backup, &plan)?;
    if let Some(e) = plan.xml_failed {
        anyhow::bail!("Playlist saved but XML update failed: {e}")
    }
    Ok(())
}

fn append(db: &MasterDb, ids: Vec<String>, cap: usize) -> Result<()> {
    let mut seen = HashSet::new();
    for node in series(db)?.values() {
        seen.extend(playlists::members(db, &node.id)?);
    }
    let pending: Vec<_> = ids
        .into_iter()
        .filter(|id| seen.insert(id.clone()))
        .collect();
    let mut left = pending.as_slice();
    while !left.is_empty() {
        let (n, list) = latest(db)?;
        let count:usize=db.conn.query_row("SELECT count(*) FROM djmdSongPlaylist WHERE PlaylistID=?1 AND coalesce(rb_local_deleted,0)=0",[&list.id],|r|r.get::<_,u32>(0))? as usize;
        if count >= cap {
            let next = n.checked_add(1).context("playlist number overflow")?;
            write_edit(
                db,
                Edit::Create {
                    name: format!("{PREFIX}{next}"),
                    parent: None,
                },
            )?;
            ensure!(latest(db)?.0 == next, "Could not verify new playlist");
            continue;
        }
        let (batch, rest) = left.split_at((cap - count).min(left.len()));
        write_edit(
            db,
            Edit::Insert {
                playlist: list.id.clone(),
                tracks: batch.to_vec(),
                before: None,
            },
        )?;
        let members = playlists::members(db, &list.id)?;
        ensure!(
            batch.iter().all(|id| members.contains(id)),
            "Playlist verification failed"
        );
        left = rest;
    }
    Ok(())
}

pub fn stamp(path: &Path) -> Result<String> {
    use std::os::unix::fs::MetadataExt;
    let m = fs::symlink_metadata(path)?;
    ensure!(m.is_file(), "Not a regular file");
    Ok(format!(
        "{}:{}:{}:{}:{}",
        m.dev(),
        m.ino(),
        m.len(),
        m.mtime(),
        m.mtime_nsec()
    ))
}

pub fn apply(
    home: &Path,
    files: &[(PathBuf, String, Option<String>)],
) -> Result<Vec<(PathBuf, String)>> {
    if files.is_empty() {
        return Ok(vec![]);
    }
    guard()?;
    let mut db = MasterDb::open()?;
    latest(&db)?;
    edit::check_schema(&db)?;
    let mut failures = vec![];
    let mut ids = vec![];
    let mut backup = None;
    // Re-plan each entry against previous inserts, including partially completed
    // batches. Never trust IDs parsed from a CLI transcript.
    for (path, expected, existing) in files {
        let result = (|| -> Result<String> {
            let canonical = fs::canonicalize(path)?;
            ensure!(
                ["dj", "albums"]
                    .iter()
                    .any(|root| canonical.starts_with(home.join("Documents").join(root))),
                "Outside music folders"
            );
            ensure!(stamp(path)? == *expected, "File changed before import");
            let id = match existing {
                Some(id) => Some(id.clone()),
                None => import::existing_row_for_path(&db, &canonical)?,
            };
            if let Some(id) = id {
                ensure!(
                    crate::library::references(&db.conn, &id, &canonical)?,
                    "Rekordbox path changed · check relocation"
                );
                return Ok(id);
            }
            // A paused download can have a readable header and a stable
            // length. Check for decoding errors before inserting it.
            let decoded = Command::new("ffmpeg")
                .args([
                    "-nostdin",
                    "-v",
                    "error",
                    "-xerror",
                    "-protocol_whitelist",
                    "file",
                    "-i",
                ])
                .arg(path)
                .args(["-map", "0:a:0", "-f", "null", "-"])
                .output()?;
            ensure!(
                decoded.status.success(),
                "Audio did not decode. Check the download and retry."
            );
            let info = audio::probe(path)?;
            ensure!(
                info.duration_secs > 0.0 && info.codec.is_some(),
                "Incomplete audio"
            );
            let row = import::plan_insert(&db, path, &info, None, None)?;
            import::check_schema(&db, &row)?;
            if backup.is_none() {
                guard()?;
                backup = Some(db.backup()?);
            }
            let b = backup.as_ref().unwrap();
            ensure!(stamp(path)? == *expected, "File changed during import");
            guard()?;
            let mut note = import::insert(&mut db, &row)?;
            note.backup = Some(b.to_string_lossy().to_string());
            note.write_beside(b)?;
            Ok(row.id)
        })();
        match result {
            Ok(id) => ids.push(id),
            Err(e) => failures.push((path.clone(), format!("{e:#}"))),
        }
    }
    append(&db, ids, CAP)?;
    Ok(failures)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn precise_names() {
        assert_eq!(number(&format!("{PREFIX}12")), Some(12));
        assert_eq!(number(&format!("{}12", PREFIX.to_uppercase())), Some(12));
        for s in [
            format!("{PREFIX}2 extras"),
            format!("folder/{PREFIX}1"),
            format!("{PREFIX}0"),
        ] {
            assert!(number(&s).is_none());
        }
    }
    // This ignored test only operates in a disposable copy below a temporary HOME.
    #[test]
    #[ignore]
    fn copied_library_rollover() -> Result<()> {
        let home = PathBuf::from(std::env::var("HOME")?).canonicalize()?;
        ensure!(
            home.starts_with("/private/tmp") && home.join(".magpie-test").is_file(),
            "test home required"
        );
        let folder = db::rekordbox_app_dir()?.canonicalize()?;
        ensure!(folder.starts_with(&home), "expected a disposable database");
        let db = MasterDb::open()?;
        let (n, p) = latest(&db)?;
        let current = playlists::members(&db, &p.id)?;
        let count:usize=db.conn.query_row("SELECT count(*) FROM djmdSongPlaylist WHERE PlaylistID=?1 AND coalesce(rb_local_deleted,0)=0",[&p.id],|r|r.get::<_,u32>(0))? as usize;
        let mut taken = HashSet::new();
        for p in series(&db)?.values() {
            taken.extend(playlists::members(&db, &p.id)?);
        }
        ensure!(count < CAP, "expected space in the test playlist");
        let candidates: Vec<String> = db
            .conn
            .prepare("SELECT ID FROM djmdContent WHERE coalesce(rb_local_deleted,0)=0")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<String>>>()?
            .into_iter()
            .filter(|id| !taken.contains(id))
            .take(CAP - count + 2)
            .collect();
        ensure!(
            candidates.len() == CAP - count + 2,
            "not enough fixture tracks"
        );
        let before = series(&db)?;
        let target = before.values().find(|x| x.id != p.id).unwrap();
        let old = playlists::members(&db, &target.id)?[0].clone();
        let mut ids = vec![old, current[0].clone()];
        ids.extend(candidates.clone());
        append(&db, ids.clone(), CAP)?;
        append(&db, ids, CAP)?;
        assert_eq!(latest(&db)?.0, n + 1);
        assert_eq!(
            playlists::members(&db, &p.id)?.len(),
            current.len() + CAP - count
        );
        assert_eq!(
            playlists::members(&db, &latest(&db)?.1.id)?,
            candidates[CAP - count..]
        );
        Ok(())
    }
}
