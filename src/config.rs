//! One immutable settings snapshot per invocation, shared by the UI and workers.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, BufRead, Write},
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
    sync::OnceLock,
};

const LOCATION: &str = "Library/Application Support/Magpie/settings.json";

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub soundcloud: Option<String>,
    pub singles: PathBuf,
    pub albums: PathBuf,
    pub downloads: PathBuf,
    pub playlist_prefix: Option<String>,
    pub ssh_host: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            soundcloud: None,
            singles: "Documents/dj".into(),
            albums: "Documents/albums".into(),
            downloads: "Downloads".into(),
            playlist_prefix: None,
            ssh_host: None,
        }
    }
}

static SETTINGS: OnceLock<Settings> = OnceLock::new();
pub fn get() -> &'static Settings {
    SETTINGS.get_or_init(Settings::default)
}

impl Settings {
    pub fn roots(&self, home: &Path) -> [PathBuf; 2] {
        [home.join(&self.singles), home.join(&self.albums)]
    }

    pub fn folders(&self, home: &Path) -> [PathBuf; 3] {
        let [dj, albums] = self.roots(home);
        [dj, albums, home.join(&self.downloads)]
    }

    fn validate(&self, home: &Path) -> Result<()> {
        if let Some(name) = &self.soundcloud {
            ensure!(
                profile(name)? == *name,
                "Expected a SoundCloud profile name"
            );
        }
        if let Some(host) = &self.ssh_host {
            validate_host(host)?;
        }
        if let Some(prefix) = &self.playlist_prefix {
            validate_prefix(prefix)?;
        }
        let folders = self.folders(home);
        for (i, p) in folders.iter().enumerate() {
            check_path(p)?;
            for other in &folders[..i] {
                ensure!(
                    !overlap(p, other),
                    "Choose separate folders. {} overlaps {}",
                    display_path(home, p),
                    display_path(home, other)
                );
            }
            ensure!(
                !overlap(p, &home.join("Library/Application Support/Magpie")),
                "Choose a folder outside Magpie’s application data"
            );
        }
        Ok(())
    }

    fn summary(&self, home: &Path, out: &mut impl Write) -> Result<()> {
        let [dj, albums, downloads] = self.folders(home);
        writeln!(
            out,
            "  SoundCloud          {}",
            self.soundcloud.as_deref().unwrap_or("off")
        )?;
        writeln!(out, "  Individual tracks   {}", display_path(home, &dj))?;
        writeln!(out, "  Albums              {}", display_path(home, &albums))?;
        writeln!(
            out,
            "  Downloads           {}",
            display_path(home, &downloads)
        )?;
        match &self.playlist_prefix {
            Some(prefix) => writeln!(
                out,
                "  Rekordbox           Collection + {prefix}1, {prefix}2, …"
            )?,
            None => writeln!(out, "  Rekordbox           Collection only")?,
        }
        writeln!(
            out,
            "  SSH host            {}",
            self.ssh_host.as_deref().unwrap_or("off")
        )?;
        let releases = device(&albums);
        if let Some(incoming) = device(&downloads)
            && [device(&dj), releases]
                .into_iter()
                .flatten()
                .any(|d| d != incoming)
        {
            writeln!(
                out,
                "\nMagpie can’t move downloads between drives automatically. Choose folders on the same drive to enable automatic moves."
            )?;
        }
        if let (Some(a), Some(b)) = (releases, device(home))
            && a != b
        {
            writeln!(
                out,
                "\nTo import full Soulseek albums automatically, keep Albums on the same drive as your home folder."
            )?;
        }
        Ok(())
    }
}

// macOS can expose a temporary home under /var and resolve it to /private/var.
fn display_path(home: &Path, path: &Path) -> String {
    let relative = path
        .strip_prefix(home)
        .ok()
        .or_else(|| path.strip_prefix(home.canonicalize().ok()?).ok());
    match relative {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

// A folder that setup will create inherits its nearest existing parent's drive.
fn device(path: &Path) -> Option<u64> {
    path.ancestors()
        .find_map(|p| fs::metadata(p).ok().map(|m| m.dev()))
}

fn overlap(a: &Path, b: &Path) -> bool {
    // Most Mac volumes are case-insensitive, including for folders yet to be created.
    let a = PathBuf::from(a.to_string_lossy().to_lowercase());
    let b = PathBuf::from(b.to_string_lossy().to_lowercase());
    a.starts_with(&b) || b.starts_with(a)
}

fn check_path(p: &Path) -> Result<()> {
    ensure!(
        p.is_absolute()
            && p.file_name().is_some()
            && !p.components().any(|c| c == Component::ParentDir)
            && !p.to_string_lossy().chars().any(char::is_control),
        "Enter a folder like ~/Music/Tracks or /Volumes/Music/Tracks"
    );
    Ok(())
}

fn folder(home: &Path, input: &str) -> Result<PathBuf> {
    let s = ['"', '\'']
        .iter()
        .find_map(|&quote| input.strip_prefix(quote)?.strip_suffix(quote))
        .unwrap_or(input);
    let p = match s.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => PathBuf::from(s),
    };
    check_path(&p)?;
    let mut parent = p.as_path();
    while !parent.try_exists()? {
        if let Ok(vol) = parent.strip_prefix("/Volumes") {
            ensure!(vol.components().count() > 1, "Connect that drive first");
        }
        parent = parent.parent().context("Missing parent")?;
    }
    ensure!(parent.is_dir(), "{} is not a directory", parent.display());
    let mut path = parent.canonicalize()?;
    if parent != p {
        path.push(p.strip_prefix(parent)?);
    }
    check_path(&path)?;
    Ok(path)
}

fn profile(input: &str) -> Result<String> {
    let slug = input
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .trim_end_matches('/');
    let slug = [
        "https://soundcloud.com/",
        "https://www.soundcloud.com/",
        "soundcloud.com/",
    ]
    .iter()
    .find_map(|prefix| slug.strip_prefix(prefix))
    .map(|s| s.strip_suffix("/likes").unwrap_or(s))
    .unwrap_or_else(|| slug.strip_prefix('@').unwrap_or(slug));
    ensure!(
        slug.bytes().any(|b| b.is_ascii_alphanumeric())
            && slug
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
        "Enter a profile name, @handle or SoundCloud profile URL"
    );
    Ok(slug.into())
}

fn validate_host(host: &str) -> Result<()> {
    ensure!(
        !host.is_empty()
            && !host.starts_with('-')
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b)),
        "Use an SSH alias or hostname without a username, port or URL"
    );
    Ok(())
}

fn validate_prefix(s: &str) -> Result<()> {
    ensure!(
        s.split('/').all(|part| !part.trim().is_empty()) && !s.chars().any(char::is_control),
        "Use a playlist name such as All 1 or a path such as DJ/All 1"
    );
    Ok(())
}

fn playlist(example: &str) -> Result<String> {
    let prefix = example.trim_end_matches(|c: char| c.is_ascii_digit());
    validate_prefix(prefix)?;
    ensure!(
        example[prefix.len()..].parse::<u32>().is_ok_and(|n| n > 0),
        "Choose a playlist whose name ends in a number, like All 1 or DJ/All 1."
    );
    Ok(prefix.to_owned())
}

// Resolve a bare example to an existing series only when its folder is unique.
// The saved prefix always includes the folder so other collections stay separate.
fn resolve_series(example: &str, prefixes: &[String]) -> Result<String> {
    let prefix = playlist(example)?;
    let lower = prefix.to_lowercase();
    if let Some(exact) = prefixes.iter().find(|p| p.to_lowercase() == lower) {
        return Ok(exact.clone());
    }
    let matches: Vec<_> = prefixes
        .iter()
        .filter(|p| {
            p.rsplit('/')
                .next()
                .is_some_and(|s| s.to_lowercase() == lower)
        })
        .collect();
    match matches.as_slice() {
        [] => Ok(prefix),
        [only] => Ok((*only).clone()),
        _ => bail!(
            "Include the playlist folder. Found {}",
            matches
                .iter()
                .map(|p| format!("{p}1"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn existing_series() -> Result<Vec<String>> {
    use rekord_ripper::{db::MasterDb, playlists};
    let db = MasterDb::open()?;
    db.conn.execute_batch("PRAGMA query_only=ON; BEGIN;")?;
    let names = playlists::names_by_id(&db)?;
    let mut all = playlists::tree(&db)?
        .iter()
        .filter(|node| !node.folder && !node.smart && !node.name.contains('/'))
        .filter_map(|node| playlist(names.get(&node.id)?).ok())
        .collect::<Vec<_>>();
    all.sort();
    all.dedup();
    Ok(all)
}

fn read(home: &Path) -> Result<Option<Settings>> {
    let path = home.join(LOCATION);
    let data = match fs::read(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result.with_context(|| format!("Reading {}", path.display()))?,
    };
    let settings: Settings = serde_json::from_slice(&data)
        .with_context(|| format!("Invalid settings in {}", path.display()))?;
    settings.validate(home)?;
    Ok(Some(settings))
}

fn save(home: &Path, settings: &Settings) -> Result<()> {
    settings.validate(home)?;
    let path = home.join(LOCATION);
    let dir = path.parent().context("Missing settings directory")?;
    fs::create_dir_all(dir)?;
    for folder in settings.folders(home) {
        fs::create_dir_all(&folder).with_context(|| format!("Creating {}", folder.display()))?;
        ensure!(
            folder.canonicalize()? == folder,
            "Check folder {}",
            folder.display()
        );
    }
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer_pretty(&mut file, settings)?;
    writeln!(file)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

// Offer old build settings during setup only. Never use a checkout's configuration
// for an unattended SSH connection or a sync on a different Mac.
fn suggestions(home: &Path) -> Settings {
    let mut settings = Settings::default();
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(".cargo/config.toml");
    if path.starts_with(home)
        && let Ok(data) = fs::read_to_string(path)
        && let Ok(doc) = toml::from_str::<toml::Table>(&data)
        && let Some(env) = doc.get("env")
    {
        let value = |key: &str| env.get(key).and_then(|v| v.as_str());
        settings.soundcloud = value("MAGPIE_SOUNDCLOUD").and_then(|s| profile(s).ok());
        settings.ssh_host = value("MAGPIE_SSH_HOST")
            .filter(|s| validate_host(s).is_ok())
            .map(String::from);
        if let Some(prefix) = value("MAGPIE_PLAYLIST_PREFIX").filter(|s| validate_prefix(s).is_ok())
        {
            settings.playlist_prefix = Some(prefix.into());
        }
    }
    settings
}

struct Wizard<R, W> {
    series: Vec<String>,
    input: R,
    output: W,
}

impl<R: BufRead, W: Write> Wizard<R, W> {
    fn ask<T>(
        &mut self,
        prompt: &str,
        default: &str,
        parse: impl Fn(&str) -> Result<T>,
    ) -> Result<T> {
        loop {
            if default.is_empty() {
                write!(self.output, "{prompt} > ")?;
            } else {
                write!(self.output, "{prompt} [{default}] > ")?;
            }
            self.output.flush()?;
            let mut line = String::new();
            ensure!(self.input.read_line(&mut line)? > 0, "Setup cancelled");
            let text = line.trim();
            ensure!(text != ":q", "Setup cancelled");
            match parse(if text.is_empty() { default } else { text }) {
                Ok(v) => return Ok(v),
                Err(e) => writeln!(self.output, "  {e}")?,
            }
        }
    }

    fn run(&mut self, home: &Path, current: Settings) -> Result<Option<Settings>> {
        writeln!(
            self.output,
            "\nMAGPIE   Setup\nPress Enter to keep a default, - to turn off an optional service, or :q to cancel.\n"
        )?;
        let mut s = current;
        let series = std::mem::take(&mut self.series);
        loop {
            s.soundcloud = self.ask(
                "SoundCloud @handle or profile URL (optional)",
                s.soundcloud.as_deref().unwrap_or("-"),
                |v| {
                    if v == "-" {
                        Ok(None)
                    } else {
                        profile(v).map(Some)
                    }
                },
            )?;
            if s.soundcloud.is_some() {
                writeln!(
                    self.output,
                    "Magpie starts with your {} newest public likes. Press Shift+L in the dashboard to load more.",
                    crate::sources::BATCH
                )?;
            }
            writeln!(
                self.output,
                "\nWhere should Magpie save your music?\nPress Enter to use the folder in brackets.\n"
            )?;
            for (label, path) in [
                ("Individual tracks", &mut s.singles),
                ("Albums", &mut s.albums),
                ("Where does your browser save downloads?", &mut s.downloads),
            ] {
                *path = self.ask(label, &display_path(home, &home.join(&*path)), |v| {
                    folder(home, v)
                })?;
            }
            writeln!(
                self.output,
                "\nMagpie automatically adds new tracks to your Rekordbox collection."
            )?;
            if let Some(prefix) = &s.playlist_prefix {
                writeln!(
                    self.output,
                    "It also adds them to the highest-numbered playlist in this series.\n\
                     {prefix}1, {prefix}2, …\n\n\
                     Press Enter to keep this series, type another playlist name,\n\
                     or type - to add tracks to your collection only.\n"
                )?;
            } else {
                writeln!(
                    self.output,
                    "Would you like Magpie to add them to a playlist too?\n\n\
                     Type a numbered playlist name like All 1, or press Enter to skip.\n"
                )?;
            }
            s.playlist_prefix = self.ask("Playlist name", "", |v| {
                if v.is_empty() {
                    Ok(s.playlist_prefix.clone())
                } else if v == "-" || v.eq_ignore_ascii_case("collection only") {
                    Ok(None)
                } else {
                    resolve_series(v, &series).map(Some)
                }
            })?;
            if let Some(prefix) = &s.playlist_prefix
                && !series.contains(prefix)
            {
                writeln!(
                    self.output,
                    "Magpie couldn’t find a matching playlist. Check the name in Rekordbox before importing."
                )?;
            }
            s.ssh_host = self.ask(
                "\nSSH host for remote sharing (optional)",
                s.ssh_host.as_deref().unwrap_or("-"),
                |v| {
                    if v == "-" {
                        Ok(None)
                    } else {
                        validate_host(v)?;
                        Ok(Some(v.into()))
                    }
                },
            )?;
            if let Err(e) = s.validate(home) {
                writeln!(self.output, "\n{e}\n")?;
                continue;
            }
            writeln!(self.output, "\nReview your settings")?;
            s.summary(home, &mut self.output)?;
            writeln!(
                self.output,
                "Existing music stays in place. Setup does not edit Rekordbox or start sharing."
            )?;
            match self.ask(
                "Save settings and create missing folders? (y/edit/n)",
                "y",
                |s| match s.to_lowercase().as_str() {
                    "yes" | "y" => Ok("yes"),
                    "edit" | "e" => Ok("edit"),
                    "no" | "n" => Ok("no"),
                    _ => bail!("Enter y, edit or n"),
                },
            )? {
                "edit" => continue,
                "yes" => return Ok(Some(s)),
                _ => return Ok(None),
            }
        }
    }
}

pub enum Startup {
    Exit,
    Preview,
    Run,
}

pub fn initialize(
    home: &Path,
    action: Option<&crate::Action>,
    interactive: bool,
) -> Result<Startup> {
    let saved = match read(home) {
        Err(e) if matches!(action, Some(crate::Action::Setup { show: false })) => {
            eprintln!("Could not load settings ({e:#}). Saving will replace them.");
            None
        }
        result => result.context("Run magpie setup to review your settings")?,
    };
    if matches!(action, Some(crate::Action::Setup { show: true })) {
        println!(
            "{} · {}",
            display_path(home, &home.join(LOCATION)),
            if saved.is_some() { "saved" } else { "defaults" }
        );
        saved.unwrap_or_default().summary(home, &mut io::stdout())?;
        return Ok(Startup::Exit);
    }
    let first = interactive && action.is_none() && saved.is_none();
    let settings = if first || matches!(action, Some(crate::Action::Setup { .. })) {
        let mut wizard = Wizard {
            series: existing_series().unwrap_or_default(),
            input: io::stdin().lock(),
            output: io::stdout().lock(),
        };
        if first {
            writeln!(
                wizard.output,
                "Welcome to Magpie. After setup, your first session opens in preview. Quit with q and relaunch for live import."
            )?;
        }
        let Some(settings) = wizard.run(home, saved.unwrap_or_else(|| suggestions(home)))? else {
            return Ok(Startup::Exit);
        };
        save(home, &settings)?;
        writeln!(wizard.output, "Saved. Run magpie setup to change settings.")?;
        if !first {
            writeln!(wizard.output, "Run magpie --preview to check your library.")?;
            return Ok(Startup::Exit);
        }
        settings
    } else {
        saved.unwrap_or_default()
    };
    SETTINGS
        .set(settings)
        .map_err(|_| anyhow::anyhow!("Settings already initialized"))?;
    Ok(if first {
        Startup::Preview
    } else {
        Startup::Run
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(home: &Path, current: Settings, answers: &str) -> Result<Option<Settings>> {
        Wizard {
            series: vec![],
            input: answers.as_bytes(),
            output: Vec::new(),
        }
        .run(home, current)
    }

    #[test]
    fn setup_round_trip_edit_disable_and_cancel() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let home = dir.path().canonicalize()?;
        let answers = "https://soundcloud.com/example-dj/likes?si=demo\n~/My Tracks\n~/Music/Albums\n~/New Files\nWeekend crates 3\nmy-host\ny\n";
        let s = run(&home, Settings::default(), answers)?.unwrap();
        assert_eq!(s.soundcloud.as_deref(), Some("example-dj"));
        assert_eq!(s.playlist_prefix.as_deref(), Some("Weekend crates "));
        assert_eq!(s.singles, home.join("My Tracks"));
        assert_eq!(s.ssh_host.as_deref(), Some("my-host"));
        assert!(!s.albums.exists());
        save(&home, &s)?;
        assert_eq!(read(&home)?, Some(s.clone()));
        assert!(s.folders(&home).iter().all(|p| p.is_dir()));
        assert!(run(&home, s.clone(), "\n\n\n\n\n\nn\n")?.is_none());
        assert!(run(&home, s.clone(), ":q\n").is_err());
        assert!(run(&home, s.clone(), "").is_err());
        assert_eq!(read(&home)?, Some(s.clone()));
        let updated = run(&home, s.clone(), "-\n\n\n\n\n-\ny\n")?.unwrap();
        assert_eq!(updated.soundcloud, None);
        assert_eq!(updated.ssh_host, None);
        assert_eq!(updated.folders(&home), s.folders(&home));
        save(&home, &updated)?;
        assert_eq!(read(&home)?, Some(updated));
        Ok(())
    }

    #[test]
    fn playlist_can_be_skipped_cleared_and_reenabled() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let home = dir.path().canonicalize()?;
        let old = run(&home, Settings::default(), "\n\n\n\nDJ/All 2\n\ny\n")?.unwrap();
        save(&home, &old)?;
        let previous = read(&home)?.unwrap();
        assert_eq!(previous.playlist_prefix.as_deref(), Some("DJ/All "));
        let keep = run(&home, previous, "\n\n\n\n\n\ny\n")?.unwrap();
        assert_eq!(keep, old);
        let cleared = run(&home, keep, "\n\n\n\n-\n\ny\n")?.unwrap();
        assert!(cleared.playlist_prefix.is_none());
        save(&home, &cleared)?;
        let restored = run(&home, read(&home)?.unwrap(), "\n\n\n\nDJ/All 3\n\ny\n")?.unwrap();
        assert_eq!(restored, old);
        Ok(())
    }

    #[test]
    fn bad_input_can_be_corrected_before_saving() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let home = dir.path().canonicalize()?;
        let s = run(&home,Settings::default(),
            "https://example.com/user\n@sample\n../bad\n~/A\n~/A/Records\n\nAll 0\nDJ#7\n-oProxyCommand\n-\n\n\n~/B\n\n\n\ny\n")?.unwrap();
        assert_eq!(s.albums, home.join("B"));
        assert_eq!(s.playlist_prefix.as_deref(), Some("DJ#"));
        assert_eq!(s.soundcloud.as_deref(), Some("sample"));
        assert!(!home.join("A").exists());
        Ok(())
    }

    #[test]
    fn nested_series_inference_requires_a_unique_match() -> Result<()> {
        let series = ["Live/Mix ".into(), "Archive/Mix ".into()];
        assert!(resolve_series("Mix 2", &series).is_err());
        assert_eq!(resolve_series("Mix 2", &series[..1])?, "Live/Mix ");
        assert_eq!(resolve_series("archive/mix 1", &series)?, "Archive/Mix ");
        assert!(playlist("Live//Mix 1").is_err());
        Ok(())
    }

    #[test]
    fn folder_prompts_and_review_use_short_paths_even_with_a_home_alias() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let home = dir.path().join("temp-home");
        let real = dir.path().canonicalize()?.join("real-home");
        fs::create_dir(&real)?;
        std::os::unix::fs::symlink(&real, &home)?;
        let mut wizard = Wizard {
            series: vec![],
            input: b"\n\n\n\n\n\n\n".as_slice(),
            output: Vec::new(),
        };
        let settings = wizard.run(&home, Settings::default())?.unwrap();
        let text = String::from_utf8(wizard.output)?;
        assert!(text.contains("Would you like Magpie to add them to a playlist too?"));
        assert!(text.contains("press Enter to skip.\n\nPlaylist name > "));
        assert!(!text.contains("couldn’t find a matching playlist"));
        assert!(text.contains("Individual tracks [~/Documents/dj]"));
        assert!(text.contains("Albums [~/Documents/albums]"));
        assert!(text.contains("Where does your browser save downloads? [~/Downloads]"));
        assert_eq!(text.matches("~/Documents/dj").count(), 2);
        assert!(!text.contains("temp-home") && !text.contains("real-home"));
        assert!(!text.contains("between drives"));
        assert_eq!(settings.singles, real.join("Documents/dj"));
        let outside = dir.path().join("real-home-other/Music");
        assert_eq!(display_path(&home, &outside), outside.to_string_lossy());
        Ok(())
    }

    #[test]
    fn defaults_and_folder_aliases() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let home = dir.path().canonicalize()?;
        let s = run(&home, Settings::default(), "\n\n\n\n\n\n\n")?.unwrap();
        assert_eq!(s.folders(&home), Settings::default().folders(&home));
        assert_eq!(s.soundcloud, None);
        assert_eq!(s.ssh_host, None);
        assert_eq!(s.playlist_prefix, None);
        fs::create_dir_all(&s.albums)?;
        std::os::unix::fs::symlink(&s.albums, home.join("link"))?;
        let mut bad = s.clone();
        bad.downloads = folder(&home, "~/link/more")?;
        assert!(save(&home, &bad).is_err());
        assert!(read(&home)?.is_none());
        Ok(())
    }
}
