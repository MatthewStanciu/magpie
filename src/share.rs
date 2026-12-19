//! Explicit one-way publication. The destination staging area is outside
//! slskd's read-only bind mount. Nothing is removed to mirror a local deletion.
use crate::library;
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, IsTerminal, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread::sleep,
    time::Duration,
};

pub fn host() -> Result<&'static str> {
    crate::config::get()
        .ssh_host
        .as_deref()
        .context("Run magpie setup to configure the SSH host for sharing")
}

const ALIASES: [&str; 2] = ["dj", "albums"];
type Roots = [PathBuf; 2];

fn resolve<'a>(roots: &'a Roots, name: &'a str) -> Result<(&'a Path, &'a str)> {
    let (alias, relative) = name.split_once('/').context("Missing folder alias")?;
    let i = ALIASES
        .iter()
        .position(|&v| v == alias)
        .context("Invalid folder alias")?;
    Ok((&roots[i], relative))
}

const SSH: &str = "/usr/bin/ssh -o BatchMode=yes -o StrictHostKeyChecking=yes -o ConnectTimeout=15 -o ServerAliveInterval=25 -o ServerAliveCountMax=3";
const HELPER: &str = "/usr/local/sbin/magpie-share";
const BATCH: u64 = 512 * 1024 * 1024;

type Stamp = (u64, i64);
struct Track {
    name: String,
    stamp: Stamp,
}

fn stamp(p: &Path) -> Result<Stamp> {
    let m = fs::symlink_metadata(p)?;
    ensure!(
        m.is_file() && m.len() > 0,
        "Missing or empty audio at {}",
        p.display()
    );
    Ok((m.len(), m.mtime()))
}

fn local(roots: &Roots) -> Result<Vec<Track>> {
    let mut tracks = vec![];
    for (alias, root) in ALIASES.iter().zip(roots) {
        for p in library::music_paths(root)? {
            let relative = p
                .strip_prefix(root)?
                .to_str()
                .context("Non-UTF8 audio path")?;
            let name = format!("{alias}/{relative}");
            ensure!(
                !name.contains('\\') && !name.chars().any(char::is_control),
                "Unsupported Soulseek path: {:?}",
                name
            );
            for component in name.split('/') {
                ensure!(
                    component.len() <= 255,
                    "Filename too long for sky: {:?}",
                    name
                );
            }
            tracks.push(Track {
                name,
                stamp: stamp(&p)?,
            });
        }
    }
    // Start both shares early, even on a very long first upload.
    tracks.sort_by(|a, b| a.name.cmp(&b.name));
    let mut singles = tracks
        .split_off(tracks.partition_point(|t| t.name.starts_with("albums/")))
        .into_iter();
    let mut albums = tracks.into_iter();
    let mut tracks = Vec::with_capacity(albums.len() + singles.len());
    while !singles.as_slice().is_empty() || !albums.as_slice().is_empty() {
        tracks.extend(singles.next());
        tracks.extend(albums.next());
    }
    Ok(tracks)
}

fn execute(cmd: &mut Command, data: &[u8]) -> Result<Vec<u8>> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()?;
    let sent = child.stdin.take().unwrap().write_all(data);
    let out = child.wait_with_output()?;
    ensure!(
        out.status.success(),
        "{} exited with {}",
        cmd.get_program().to_string_lossy(),
        out.status
    );
    sent?;
    Ok(out.stdout)
}

fn remote(action: &str, data: &[u8]) -> Result<Vec<u8>> {
    let mut parts = SSH.split_whitespace();
    execute(
        Command::new(parts.next().unwrap())
            .args(parts)
            .args([host()?, HELPER, action]),
        data,
    )
}

struct Disk {
    free: u64,
    tracks: HashMap<String, Stamp>,
    dates: HashMap<String, String>,
}
fn inventory(raw: &str) -> Result<Disk> {
    let (space, list) = raw.split_once('\n').context("Missing sky disk space")?;
    let mut tracks = HashMap::new();
    let mut dates = HashMap::new();
    for line in list.split_terminator('\0') {
        let mut fields = line.splitn(3, '\t');
        let size = fields.next().context("Missing file size")?.parse()?;
        let date = fields.next().context("Missing date")?;
        let modified = date.split('.').next().unwrap().parse()?;
        let name = fields.next().context("Missing track name")?.to_owned();
        ensure!(
            dates.insert(name.clone(), date.to_owned()).is_none(),
            "Duplicate sky path"
        );
        tracks.insert(name, (size, modified));
    }
    Ok(Disk {
        free: space.trim().parse()?,
        dates,
        tracks,
    })
}
fn disk() -> Result<Disk> {
    inventory(std::str::from_utf8(&remote("inventory", &[])?)?)
}

fn alias_directory(roots: &Roots) -> Result<tempfile::TempDir> {
    let dir = tempfile::tempdir()?;
    for (alias, folder) in ALIASES.iter().zip(roots) {
        std::os::unix::fs::symlink(folder, dir.path().join(alias))?;
    }
    Ok(dir)
}

fn send_batch(roots: &Roots, tracks: &[Track], retry: bool) -> Result<()> {
    let mut names = Vec::new();
    let mut hashes = String::new();
    for track in tracks {
        let (folder, relative) = resolve(roots, &track.name)?;
        let p = folder.join(relative);
        ensure!(
            stamp(&p)? == track.stamp && p.canonicalize()? == p,
            "Audio changed during sync: {}",
            track.name
        );
        let mut hash = Sha256::new();
        io::copy(&mut File::open(&p)?, &mut hash)?;
        hashes.push_str(&format!("{:x}  {}\n", hash.finalize(), track.name));
        names.extend_from_slice(track.name.as_bytes());
        names.push(0);
    }
    // Keep the server's two fixed folder names even when local paths are
    // unrelated. Only explicit --files-from entries cross the connection.
    let aliases = alias_directory(roots)?;
    let mut transfer = Command::new("/usr/bin/rsync");
    transfer.current_dir(aliases.path()).args([
        "-t",
        "--from0",
        "--files-from=-",
        "--timeout=180",
        "--partial-dir=/mnt/sky-music/.partial",
        "-e",
        SSH,
    ]);
    if retry {
        transfer.arg("--checksum");
    }
    transfer
        .arg(format!("--rsync-path={HELPER} receive"))
        .arg("./")
        .arg(format!("{}:/mnt/sky-music/.incoming/", host()?));
    execute(&mut transfer, &names)?;
    for t in tracks {
        ensure!(
            stamp(&aliases.path().join(&t.name))? == t.stamp,
            "File changed during upload: {}",
            t.name
        );
    }
    remote("publish", hashes.as_bytes())?;
    Ok(())
}

fn report(d: &Disk) -> Result<usize> {
    let bytes: u64 = d.tracks.values().map(|t| t.0).sum();
    println!(
        "{} verified files on sky · {:.2} GB · {:.2} GB free",
        d.tracks.len(),
        bytes as f64 / 1e9,
        d.free as f64 / 1e9
    );
    let shares: serde_json::Value = serde_json::from_slice(&remote("status", &[])?)?;
    let mut n = 0;
    for alias in ["dj", "albums"] {
        let share = shares["local"]
            .as_array()
            .context("No local shares")?
            .iter()
            .find(|s| s["alias"] == alias && s["isExcluded"] == false)
            .with_context(|| format!("Missing slskd share {alias}"))?;
        let count = share["files"].as_u64().context("Missing share count")? as usize;
        println!("  {alias} · {count} indexed by slskd");
        n += count;
    }
    Ok(n)
}

fn retry<T>(mut f: impl FnMut(bool) -> Result<T>) -> Result<T> {
    for attempt in 0..=6 {
        match f(attempt > 0) {
            Ok(value) => return Ok(value),
            Err(e) if attempt < 6 => {
                let wait = 15 << attempt;
                eprintln!("{} · {e:#} · retrying in {wait}s", chrono::Local::now());
                sleep(Duration::from_secs(wait))
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

pub fn run(home: &Path, dry_run: bool, status: bool) -> Result<()> {
    host()?;
    let roots = crate::config::get().roots(home);
    let dir = home.join("Library/Application Support/Magpie/sky");
    let _lock = if dry_run || status {
        if let Ok(lock) = File::open(dir.join("share.lock"))
            && let Err(std::fs::TryLockError::WouldBlock) = lock.try_lock()
        {
            println!("Sync in progress on this Mac");
        }
        None
    } else {
        fs::create_dir_all(&dir)?;
        let f = File::create(dir.join("share.lock"))?;
        f.try_lock().context("A music sync is already running")?;
        Some(f)
    };
    let d = if status || dry_run {
        disk()?
    } else {
        retry(|_| disk())?
    };
    let indexed = if status || dry_run {
        report(&d)?
    } else {
        retry(|_| report(&d))?
    };
    if status {
        return Ok(());
    }
    let tracks = local(&roots)?;
    let total = tracks.len();
    let pending: Vec<_> = tracks
        .into_iter()
        .filter(|t| d.tracks.get(&t.name) != Some(&t.stamp))
        .collect();
    let bytes: u64 = pending.iter().map(|t| t.stamp.0).sum();
    println!(
        "{} of {total} tracks to publish · {:.2} GB · no deletions",
        pending.len(),
        bytes as f64 / 1e9
    );
    if dry_run {
        return Ok(());
    }
    if pending.is_empty() && indexed == d.tracks.len() {
        return Ok(());
    }
    let growth: u64 = pending
        .iter()
        .map(|t| {
            t.stamp
                .0
                .saturating_sub(d.tracks.get(&t.name).map_or(0, |a| a.0))
        })
        .sum();
    ensure!(
        growth + BATCH < d.free,
        "Insufficient space on the music volume (including 512 MiB working room)"
    );
    let mut remaining = pending.as_slice();
    let mut first = true;
    while !remaining.is_empty() {
        let target = if first { 32 * 1024 * 1024 } else { BATCH };
        let mut bytes = 0;
        let mut n = 0;
        while n < remaining.len() && bytes < target {
            bytes += remaining[n].stamp.0;
            n += 1;
        }
        let (batch, next) = remaining.split_at(n);
        println!(
            "{} · uploading {} tracks ({:.1} MB)",
            chrono::Local::now(),
            n,
            bytes as f64 / 1e6
        );
        retry(|again| send_batch(&roots, batch, again))?;
        println!(
            "{} · {}/{} verified",
            chrono::Local::now(),
            total - next.len(),
            total
        );
        if !next.is_empty() {
            retry(|_| remote("scan", &[]))?;
        }
        first = false;
        remaining = next;
    }
    retry(|_| remote("scan", &[]))?;
    let refreshed = retry(|_| disk())?;
    ensure!(
        pending
            .iter()
            .all(|t| refreshed.tracks.get(&t.name) == Some(&t.stamp)),
        "Some published files need another sync"
    );
    for _ in 0..10 {
        sleep(Duration::from_secs(6));
        if retry(|_| report(&refreshed))? == refreshed.tracks.len() {
            return Ok(());
        }
    }
    bail!("Verified on disk. Check indexing with magpie share --status")
}

fn eligible(name: &str) -> bool {
    (name.starts_with("dj/") || name.starts_with("albums/"))
        && library::is_audio(Path::new(name))
        && !name.contains('\\')
        && !name.chars().any(char::is_control)
        && name
            .split('/')
            .all(|s| !s.is_empty() && !s.starts_with('.'))
}
fn obsolete(roots: &Roots, d: &Disk, tracks: &[Track]) -> Result<Vec<String>> {
    for prefix in ["dj/", "albums/"] {
        ensure!(
            tracks.iter().any(|t| t.name.starts_with(prefix)),
            "Empty local {prefix} folder. Check storage before reviewing removals"
        );
    }
    let names: std::collections::HashSet<_> = tracks.iter().map(|t| t.name.as_str()).collect();
    let mut result = vec![];
    for name in d.tracks.keys() {
        if !eligible(name) || names.contains(name.as_str()) {
            continue;
        }
        // Exclude case/Unicode aliases, unreadable locations, links and local
        // iCloud placeholders even when the audio walker did not list them.
        let (root, relative) = resolve(roots, name)?;
        let path = root.join(relative);
        let mut dir = root.to_owned();
        let mut skip = false;
        for part in relative.split('/') {
            if dir.join(format!(".{part}.icloud")).try_exists()? {
                skip = true;
                break;
            }
            dir.push(part);
            match fs::symlink_metadata(&dir) {
                Ok(m) if m.is_symlink() || dir == path => {
                    skip = true;
                    break;
                }
                Ok(_) => (),
                Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                Err(e) => return Err(e.into()),
            }
        }
        if !skip {
            result.push(name.clone())
        }
    }
    result.sort();
    Ok(result)
}

fn selection(text: &str, count: usize) -> Result<Vec<usize>> {
    use std::collections::BTreeSet;
    if text.trim() == "all" {
        return Ok((0..count).collect());
    }
    let mut selected = BTreeSet::new();
    for part in text.trim().split(',') {
        let (a, b) = part.trim().split_once('-').unwrap_or((part, part));
        let (a, b) = (a.trim().parse::<usize>()?, b.trim().parse::<usize>()?);
        ensure!(a >= 1 && a <= b && b <= count, "Invalid selection");
        selected.extend(a - 1..b);
    }
    Ok(selected.into_iter().collect())
}
fn prompt(s: &str) -> Result<String> {
    print!("{s}");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(answer.trim().to_owned())
}
pub fn reconcile(home: &Path, apply: bool) -> Result<()> {
    host()?;
    let roots = crate::config::get().roots(home);
    let _lock = if apply {
        ensure!(
            io::stdin().is_terminal() && io::stdout().is_terminal(),
            "Review in an interactive terminal"
        );
        let dir = home.join("Library/Application Support/Magpie/sky");
        fs::create_dir_all(&dir)?;
        let f = File::create(dir.join("share.lock"))?;
        f.try_lock().context("A music sync is already running")?;
        Some(f)
    } else {
        None
    };
    let tracks = local(&roots)?;
    let d = disk()?;
    let names = obsolete(&roots, &d, &tracks)?;
    let pending: Vec<_> = tracks
        .iter()
        .filter(|t| d.tracks.get(&t.name) != Some(&t.stamp))
        .collect();
    let total: u64 = names.iter().map(|name| d.tracks[name].0).sum();
    println!(
        "{} local · {} on sky · {} new or changed locally · {:.2} GB free",
        tracks.len(),
        d.tracks.len(),
        pending.len(),
        d.free as f64 / 1e9
    );
    println!(
        "Only on sky by path · {} files · {:.2} GB. These may be the only copies.",
        names.len(),
        total as f64 / 1e9
    );
    for (idx, name) in names.iter().enumerate() {
        let stamp = d.tracks[name];
        let moved = pending.iter().find(|t| t.stamp == stamp);
        println!(
            "{:>4}  {:>7.1} MB  {}{}",
            idx + 1,
            stamp.0 as f64 / 1e6,
            name,
            moved
                .map(|m| format!("  · possible move to {} (not yet synced)", m.name))
                .unwrap_or_default()
        );
    }
    if names.is_empty() {
        return Ok(());
    }
    if !apply {
        println!("No changes. Use magpie share --reconcile --apply to review and select removals.");
        return Ok(());
    }
    let input = prompt("Select remote files (1,3-5 or all). Enter cancels > ")?;
    if input.is_empty() {
        return Ok(());
    }
    let ids = selection(&input, names.len())?;
    let mut bytes = 0;
    for &i in &ids {
        println!("Remove from sky only  {}", names[i]);
        bytes += d.tracks[&names[i]].0;
    }
    let confirm = format!("REMOVE {}", ids.len());
    if prompt(&format!(
        "Permanently delete {:.2} GB on sky. Type {confirm} > ",
        bytes as f64 / 1e9
    ))? != confirm
    {
        println!("Cancelled");
        return Ok(());
    }
    let check = disk()?;
    let candidates = obsolete(&roots, &check, &local(&roots)?)?;
    let mut body = String::new();
    for i in &ids {
        let name = &names[*i];
        ensure!(
            candidates.binary_search(name).is_ok()
                && check.tracks[name] == d.tracks[name]
                && check.dates[name] == d.dates[name],
            "Inventory changed. Review again before removing {name}"
        );
        body.push_str(&format!(
            "{}\t{}\t{}\n",
            d.tracks[name].0, d.dates[name], name
        ));
    }
    remote("remove", body.as_bytes())
        .context("Removal incomplete. Run --reconcile again to check the current inventory")?;
    remote("scan", &[]).context("Removal completed. Could not refresh the slskd index")?;
    let after = disk()?;
    ensure!(
        ids.iter().all(|i| !after.tracks.contains_key(&names[*i])),
        "Check sky inventory"
    );
    println!(
        "Verified {} removals · {:.2} GB free · slskd rescan requested",
        ids.len(),
        after.free as f64 / 1e9
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn audio_only_and_both_folders_first() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let p = dir.path();
        for d in ["dj/.private", "albums/Release", "dj/December"] {
            fs::create_dir_all(p.join(d))?;
        }
        for f in [
            "dj/.private/voice.mp3",
            "dj/.hide.aac",
            "dj/December/a.WAV",
            "albums/Release/01.FLAC",
            "albums/Release/02.mp3",
            "albums/Release/info.txt",
            "dj/notes.sqlite",
            "dj/song.flac.part",
            "dj/cover.jpg",
        ] {
            fs::write(p.join(f), b"sample")?;
        }
        std::os::unix::fs::symlink(p.join("dj/.private"), p.join("dj/link"))?;
        let roots = [p.join("Loose files"), p.join("LPs")];
        fs::rename(p.join("dj"), &roots[0])?;
        fs::rename(p.join("albums"), &roots[1])?;
        let files = local(&roots)?;
        let aliases = alias_directory(&roots)?;
        for file in &files {
            assert_eq!(stamp(&aliases.path().join(&file.name))?, file.stamp);
        }
        assert_eq!(
            files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
            [
                "dj/December/a.WAV",
                "albums/Release/01.FLAC",
                "albums/Release/02.mp3"
            ]
        );
        Ok(())
    }

    #[test]
    fn inventory_preserves_unicode_spaces_and_timestamps() -> Result<()> {
        let disk = inventory("1234\n8272\t123.0000000000\talbums/Å!/02 it's me.flac\0")?;
        assert_eq!(disk.free, 1234);
        assert_eq!(disk.tracks["albums/Å!/02 it's me.flac"], (8272, 123));
        assert!(inventory("no volume").is_err());
        Ok(())
    }
    #[test]
    fn only_remote_audio_can_be_selected() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        for name in ["dj", "albums"] {
            fs::create_dir(root.join(name))?;
            fs::write(root.join(name).join("one.wav"), b"test")?;
        }
        std::os::unix::fs::symlink(root.join("dj/one.wav"), root.join("dj/link.mp3"))?;
        fs::write(root.join("dj/.cloud.wav.icloud"), b"x")?;
        let roots = [root.join("dj"), root.join("albums")];
        let d = inventory(
            "5\n1\t2.0\tdj/one.wav\0\
            1\t2.0\tdj/old name.mp3\0\
            1\t2.0\tdj/link.mp3\0\
            1\t2.0\tdj/cloud.wav\0\
            1\t2.0\talbums/sub/audio.FLAC\0\
            1\t2.0\talbums/sub/cover.jpg\0\
            1\t2.0\talbums/../x.wav\0\
            1\t2.0\tdj/.hidden/a.mp3\0\
            1\t2.0\toutside/a.wav\0",
        )?;
        assert_eq!(
            obsolete(&roots, &d, &local(&roots)?)?,
            ["albums/sub/audio.FLAC", "dj/old name.mp3"]
        );
        assert!(obsolete(&roots, &d, &[]).is_err());
        assert_eq!(selection("1, 2-4, 3", 5)?, [0, 1, 2, 3]);
        for s in ["0", "1-7", "4-2", "-1", "1,", "yes"] {
            assert!(selection(s, 5).is_err())
        }
        Ok(())
    }
}
