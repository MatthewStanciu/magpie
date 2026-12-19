# Magpie

A terminal app for DJs on macOS. Magpie brings SoundCloud likes and links from Apple Shortcuts into one queue, finds places to get each release, and adds downloaded music to your Rekordbox Collection. You can also have it file tracks in a numbered playlist. It runs on demand. Press **q** to quit.

**Start in preview mode.** Live mode can move audio out of Downloads, edit the Rekordbox database and prune old Rekord Ripper backups. Back up your library before your first live session.

## First launch

Install stable Rust and Cargo, `yt-dlp`, `curl`, FFmpeg (including `ffprobe`) and the `rekord-ripper` CLI. Close Rekordbox. From the project directory, run

```sh
cargo build --release --locked
export PATH="$PWD/target/release:$PATH"
magpie
```

Magpie walks you through setup on the first interactive launch and opens the dashboard in **preview**. Press **Enter** to keep a suggestion. Use **-** to turn off an optional service. At the summary, **edit** revisits your answers and **n** cancels. You can also type `:q` at any prompt.

| Setting | What to enter |
| --- | --- |
| SoundCloud | A public profile URL or handle. Leave it off to use only shared links. |
| Singles and albums | Two separate folders. The defaults are `~/Documents/dj` and `~/Documents/albums`. |
| Browser downloads | Where your browser saves music, normally `~/Downloads`. Keep all three folders separate and on the same volume as your home directory for automatic moves. |
| Rekordbox playlist | Press **Enter** during first setup for **Collection only**. To file tracks in a playlist too, enter an existing numbered playlist such as `Club picks 3` or `DJ/Club picks 3`. |
| SSH host | Optional. Leave it off unless you have set up the remote sharing helper described below. |

To switch an existing setup to **Collection only**, run `magpie setup`, type **-** at the playlist prompt and confirm. Pressing **Enter** keeps an existing selection. In Collection only mode, Magpie leaves playlists untouched and treats tracks already in your Collection as filed.

Magpie creates missing folders after you confirm. Changing paths leaves your existing files in place. The first scan of a new music folder puts existing unfiled tracks in **Downloaded** for review. A new browser folder starts watching from its first scan. In this guide, Downloads means your chosen browser folder.

Run `magpie setup` to change settings or `magpie setup --show` to inspect them. Setup alone exits without starting a session. Settings live in `~/Library/Application Support/Magpie/settings.json` and take effect on the next launch. Existing users building from a checkout under their home directory can confirm their old `.cargo/config.toml` values during setup. No rebuild is needed when settings change. Keep the checkout in place if you use the optional Bandcamp extension.

## Start here

```sh
magpie --preview   # Refresh the dashboard without moving audio or writing to Rekordbox
magpie queue       # Print the cached outstanding items offline
magpie             # Live mode, including automatic moves and Rekordbox imports
```

**Preview saves changes to Magpie's own database**, including your exclusions and matches. It leaves Downloads, the music folders and Rekordbox alone. The first successful inventory establishes the review backlog. Later scans can queue newly discovered files for the next live session.

**Close Rekordbox before using live mode.** Keep it closed until Magpie has finished filing and you have quit. Magpie checks for a running Rekordbox process before edits, makes backups through Rekord Ripper and verifies Collection entries and any requested playlist membership after writing. Backups and undo notes live in `~/Library/Application Support/rekord-ripper/backups` and can take up substantial disk space. A batch can partially succeed. Check **Downloaded** for errors before trying again. Analysis and USB export are handled in Rekordbox.

## Rekordbox backups

Run `magpie backups` to see the timestamp IDs, size, and retention status. Magpie keeps the latest **10** ordinary backup sets, the newest ordinary set from each of the last **14 days with backups** (Mac local time), and every protected restore point. These groups can overlap. Daily retention selects existing copies. No scheduled jobs run.

```sh
magpie backups create "Before library cleanup"    # Close Rekordbox first
magpie backups                                  # Show restore points
magpie backups prune                            # Preview expired sets
magpie backups prune --apply                    # Move expired sets to Trash
```

Use `magpie backups pin ID "My label"` to protect a copy already listed, and `magpie backups unpin ID` to return it to regular retention. Substitute the complete timestamp ID from the list. A restore point is a protected Rekord Ripper database backup. It excludes audio and Magpie data. These commands never restore over the current database.

After a successful live filing batch is verified, Magpie applies this policy to the shared Rekord Ripper backups folder, including sets made by the standalone CLI. Database, WAL, SHM, playlist XML and undo notes for each timestamp travel together. The preview dashboard never prunes. To recover a trashed set, return the files inside its Trash folder to the backups directory. Empty Trash only once you no longer need those copies.

## Dashboard

Magpie immediately shows the saved queue, then refreshes public SoundCloud likes if configured, checks iCloud and scans the music folders. It searches one request at a time with `rekord-ripper shop --json`. Opening a request prioritizes it after the current lookup. Results are cached for a day. A partial search keeps the successful results and retries after 15 minutes. Use **r** for an earlier retry. The first launch after upgrading refreshes older Bandcamp-only suggestions.

Magpie starts with your **50 newest public SoundCloud likes**. On later launches it checks recent likes and looks farther back if it hasn't reached a saved like. The SoundCloud line shows how many likes Magpie has saved in total, how many it checked this time and how many were new.

Press **Shift+L** to load up to 50 more unsaved likes, newest first. Repeat to go farther back. Magpie shows **End of public likes** when it reaches the end. To load everything at once, run `magpie sync --all`.

| Tab | Contents |
| --- | --- |
| Wanted | Saved likes and shared links with no confident file match |
| Downloaded | Local tracks awaiting review, import, playlist placement or relocation |
| Filed | Discoveries and new files added to the Collection and, if selected, a playlist in your series |
| Excluded | Recordings longer than 15 minutes and items excluded with **x** |

Use **Tab** or **←/→** to switch tabs, **j/k** or **↓/↑** to move, **/** to search, **Enter** to apply and **Esc** to clear a filter. **l** opens the complete library audit.

| Key | Action |
| --- | --- |
| **Shift+L** | Load up to 50 more public SoundCloud likes |
| **B** then **d** | Show downloads, including paused, failed and cancelled items |
| **p** | Pause or resume downloads across sessions |
| **Enter** or **v** on Wanted | Review sources, versions, prices and formats |
| **b** / **o** | Open the artist link (or first Bandcamp suggestion, then original URL) / open the original discovery |
| **C** | Review saved pages. Press **Enter** to open one or **c** to remove it |
| **e** / **r** | Enter a better artist and title for the lookup / clear a cached result to retry |
| **m** on a discovery | Match a unique fragment of a local file path. Submit an empty value to clear the match |
| **x** | Exclude an item. In **Excluded**, press **x** to restore it, even if it is over 15 minutes |
| **f** or **Enter** on a local file | Reveal it in Finder |
| **a** / **A** in live mode | Queue a review file / files with the same album tag in the same folder. Confirm with **y** |

### Review a local match

A trailing promotional hashtag like `#offthatlala` can be ignored for an exact normalized artist and matching base title when both durations are known and within two seconds. Version markers like `#VIP` and `#ClubRemix` stay significant. Magpie remembers matched files by filesystem identity, size and modification time. For confirmed matches it also saves a SHA-256 checksum so a unique identical copy can follow a move between disks.

**Possible**, **Ambiguous**, **Changed** and **Missing** on Wanted pause new source recommendations and automatic bulk selection for that discovery. The details show a candidate when available. Use **f** to reveal it, **y** to confirm, **m** to pick a different path, or **M** to dismiss the candidate and check for another. When no candidates remain, regular acquisition resumes. **M** on Missing forgets the unavailable match. Use **m** to override a dismissal. Editing the search title resets that discovery’s matching history. Previously submitted jobs remain visible for cancellation. Matching a discovery doesn't move a file or repair Rekordbox paths.

The duration rule applies to individual recordings. Exactly 15 minutes, unknown durations and a whole album's combined length do not trigger it. Excluded discoveries skip background searches and won't trigger moves from Downloads. Matched excluded files skip automatic imports. Your choices survive a sync. Excluding a filed item leaves the audio and existing playlist entries intact.

## Batch acquisition

The bulk view and confirmation screen show a **Bandcamp total in USD** for the releases selected for approval. Magpie uses the [ECB daily reference rates](https://www.ecb.europa.eu/stats/eurofxref/eurofxref-daily.xml) for estimates marked **≈**. The subtotal excludes unpriced items. Duplicate releases and tracks covered by selected albums count once. Checkout taxes and payment conversion rates can change the final amount.

1. Quit Rekordbox, run `magpie` and press **B**. This view covers all outstanding Wanted requests, even when the dashboard is filtered. `magpie --preview` lets you review and save choices without approving a batch.
2. Move with **j/k**. **Enter** opens the source list. On a store search row, **Enter** opens the search in your browser and keeps the current selection. If you find a release yourself, copy its Bandcamp track or album URL and press **v** in the source list to use it. Artist links come first. Exact matches are proposed and uncertain versions and SoundCloud fallbacks start unchecked. **Space** toggles the current item. **x** in this view means manual only, including for later sessions. **Space** restores it. The dashboard's **x** still excludes a discovery entirely. Manual items stay in Wanted and files you acquire yourself still match.
3. Wait for prices. Magpie prefers the containing album when Bandcamp lists one. **a** switches between the album and its track. For an album link, a single is available when Magpie can identify its track. **$** edits the amount in the displayed currency. Name-your-price items default to approximately US$1 using the ECB reference feed when available. Unknown amounts and free-only releases require manual attention. Albums include the whole release even when you skip a separate request for one of their tracks.
4. Press **b** for Bandcamp only, or **B** for every checked source. Review the exact list and press **y**. **Esc** cancels. Repeat URLs and known tracks covered by an album are counted once. Press **d** to watch the downloads.
5. When you approve a batch containing Bandcamp releases, Magpie opens **Magpie Cart** in Arc. If there are no new Bandcamp picks, **b** reopens the current approvals. You can also use **Extensions → Magpie Cart** in Arc. Use **Refresh from Magpie** if an existing tab shows an older list. Uncheck any releases you want to omit and click **Add checked releases to cart**. Keep the tab open until you see the verified count. Magpie checks the selected release links on a fresh Bandcamp page, retries missing releases once and checks the entire selection again. It names any remaining misses and stops if it cannot read the cart or confirm a price. Review the cart on Bandcamp and handle checkout yourself. Changes in Magpie do not remove items already in the website cart. Free downloads, login prompts, artist gates and checkout stay in the browser. **n** opens approved pages one at a time and **o** opens the selected page.
6. Download purchases in FLAC to Downloads. Leave Magpie running. It watches for stable downloads and checks approved Bandcamp album ZIPs named like `Artist - Release.zip`. It requires matching album and artist tags and the expected track count before moving staged audio into a new folder in your albums folder. Magpie saves covers, PDFs and text files alongside the album. After a live scan confirms every track is filed and the extracted files are intact, it moves the original ZIP to macOS Trash. A changed ZIP, missing track or extra, or unsupported file inside keeps the ZIP in Downloads. Pending checks survive a restart. Preview never moves ZIPs, and archives imported before version 0.8.2 stay untouched. Check **Downloaded** and **Filed**. Unpack ambiguous releases manually and use **m** for missed matches.

The Arc helper is an unpacked Chromium extension from [ops/magpie-cart](ops/magpie-cart). It needs access to Bandcamp pages. If reinstalling, load this directory from Manage Extensions → Developer mode → Load unpacked. Keep the folder in place. Magpie writes only approved release details, URLs and prices to the extension’s private, ignored `batch.json` file. A live inventory scan removes resolved releases from the extension list. Open review tabs check for removals every five seconds while visible, preserving your other checkboxes. Pasted lists stay manual. The extension does not read Downloads or change the website cart during a refresh. No server is required. Run `magpie cart --export` to refresh that file from outstanding approvals or **c** in the batch view to copy a list for manual paste. `magpie cart` refreshes public prices and lists candidates without approving them.

### Download queue

Press **B** on the dashboard, then **d** to see active jobs first. The same queue handles single and bulk approvals. Up to three SoundCloud or direct audio downloads and three Soulseek downloads can run at once. Each group advances independently. Magpie shows the peer queue position or transfer progress when available. For SoundCloud, the partial file size gives a speed estimate. Percent and ETA appear when the downloader supplies a fragment count.

| Key in the bulk view | Action |
| --- | --- |
| **d** | Toggle between downloads and all sources |
| **p** | Pause all downloads or resume them. This setting survives a restart and also applies to new approvals. |
| **Space** or **x** on an active or waiting row | Cancel one and leave it on Manual. **Space** on a Manual row restores it for review. |
| **r** then **y** | Requeue just the selected failed or Manual download after reviewing its source |
| **Shift+X** then **y** | Cancel all waiting, paused and active downloads. **Esc** dismisses the prompt. |
| **Esc** | Go back and keep downloading |
| **q** or **Ctrl-C** while browsing | Quit Magpie and keep the approvals for the next live session |

Quitting stops local workers. A Soulseek transfer can continue on sky, and Magpie asks Rekord Ripper to reattach on the next live launch. SoundCloud and direct downloads restart from the beginning. Preview never resumes downloads. Failed, cancelled and Manual items need approval again. Magpie checks that each request is still wanted before it starts and before it saves.

After cancelling a Soulseek download, wait for **Stopped on sky**. To choose a different format, use **Space** on the Manual row to restore it for review. Return to Wanted and press **r** on the track to refresh its offers. Press **Enter** to choose a replacement. In the downloads list, **r** retries the previous selection.

Pause and cancel stop local workers, including their child processes, and request cancellation for the matching active slskd transfers. This can cost a queue position. If Magpie cannot confirm a remote stop, check slskd. An explicit pause or cancellation still holds locally. These controls leave saved files, browser approvals, Bandcamp and existing Rekordbox entries alone. The file watcher can still import completed music.

### Reset a Bandcamp batch

In the bulk view (**Shift+B**), press **Shift+C** to review outstanding Bandcamp approvals and **y** to return them to **Include**. **Esc** cancels. The terminal equivalent, `magpie cart --reset`, applies immediately. Both keep track and album choices, price overrides, bookmarks and other sources. They clear the extension's approval list and leave Bandcamp's website cart alone.

The header counts **Browser** (approved, still to open) and **Opened** (opened or sent to Bandcamp, waiting for files) separately. Magpie cannot see you remove items on Bandcamp. To repeat the handoff after resetting, press **b**, review the Bandcamp list and press **y**. Magpie opens the review tab in Arc. Approve again before downloading album ZIPs for automatic filing.

## Review and acquire

Press **Enter** on a Wanted item. Move with **j/k** or the arrow keys. Use **g/G** to jump to the first or last option, **r** to refresh and **Esc** to return to Wanted.

1. **Artist link.** The SoundCloud buy link comes first, including Hypeddit or an artist landing page. **Enter** opens the page. Handle any follow, login or download gates yourself.
2. **Bandcamp.** Select a track and press **a** to look for its containing EP or album on the track page. If found, Magpie selects the release. **Enter** opens the selected page and **c** toggles a bookmark in the local shortlist. Review saved pages with **C** from the dashboard. Prices belong to individual offers, and `?` means unknown. Verify the recording and price, add your choices to the website cart and complete checkout and download in the browser. For purchases outside the batch flow, unzip albums before filing.
3. **Soulseek.** Magpie shows offers advertised as FLAC, WAV, AIFF or MP3 320. It prioritizes matching durations and titles, then that format order. Check the version, peer path and duration. **≠ length** flags differences over four seconds. Several peers can offer the same track. AIFF downloads must contain uncompressed PCM audio in an AIFF container. Both .aif and .aiff filenames work.
4. **Other options.** Bandcamp, Beatport and Amazon search links open in the browser. For a SoundCloud discovery the fallback targets that exact track. For other single-track links Magpie can show SoundCloud search candidates. A SoundCloud fetch may be a lossy stream.

**Soulseek albums.** Highlight a Soulseek track in Offers and press **a**. Magpie reads that peer’s folder and shows the tracklist, format, size and available runtime. A star marks the original selection. Check the edition and completeness, then press **y** to fetch all tracks or **Esc** to keep the single. Preview mode only lists the tracks.

In **B**, press **a** on a Soulseek pick or inside its source list, then **Enter** to include the folder in your bulk review. Press **a** on the album row to return to the original track. The plan counts an album and its matching singles from the same peer folder once. Confirm the plan as usual.

Magpie downloads one audio file at a time from the chosen peer. It skips artwork and other supported sidecars. A folder must contain at least two tracks in one supported format. Locked files, mixed formats, duplicate positions, conflicting album titles, multi-disc tags and mismatched track counts require review. Untagged releases rely on your tracklist check. **B** then **d** shows progress. After a failure, **r** and **y** retry the same folder, reusing verified tracks. Magpie keeps partial albums outside the library in its review directory. Only a complete folder moves into your albums folder, where the watcher can file all tracks. It prefers album artist and title tags for the folder name, falls back to the peer folder name and never overwrites a release.

**Soulseek single-track retries.** Both the individual and batch screens show the number of backup peers before confirmation. Magpie tries your chosen peer first. If slskd reports a failed transfer or an unavailable peer, Magpie tries up to three other users from the approved search results, one at a time. Backups must match the selected offer's title, artist evidence, format and duration within two seconds. Check any **≠ length** warning before approving. The selected version can differ from the original discovery.

**Soulseek queue timeout.** After two minutes in the same peer queue position, Magpie checks the exact transfer on sky and requests cancellation if it is still queued there. A queue position change resets the timer. The same timeout applies when the peer gives no position. The timer starts when the live fetcher observes the queue and resets on relaunch. It applies to singles and individual album tracks. Magpie tries the next approved same-format peer only after confirming the stop. With no backup it marks the download failed and frees the slot. Retry an album to resume from the missing track.

For transfers already downloading with an approved backup, Magpie checks for a stall after three minutes without progress, comparing exact byte counts five seconds apart. A restart preserves the last attempted peer and remaining approved alternatives. The attempts share a 30-minute limit per track per session. If a remote stop cannot be confirmed, check slskd. Manual cancellation, local errors and failed audio checks stop retries. If all matching peers fail, refresh offers from Wanted with **r** and review the new results.

**Live fetch.** For a Soulseek or SoundCloud recording you have permission to download, press **Enter**, verify the selected offer and press **y** to fetch it. Any other key cancels the prompt. Preview disables fetches. Magpie queues the approved recording, stages each transfer outside the watched folders and checks the result with ffprobe. A successful single-file fetch is linked directly to the request and saved without overwriting to your singles folder. The existing watcher handles import. A refused file from a completed fetch stays in `~/Library/Application Support/Magpie/review` for inspection. The checks verify the reported codec, MP3 bitrate and available duration against the offer. They cannot establish the original mastering quality or identify every lossy transcode.

Opening a page or saving a bookmark never marks a track acquired. For a browser download, keep Magpie open to detect the file as described below. If tags do not match, move the music into the appropriate folder and use **m** on the discovery to match the file.

## Optional Soulseek integration

Configure slskd in Rekord Ripper and verify the connection with `rekord-ripper shop --backend soulseek "artist title"`. Magpie uses Rekord Ripper’s stored credentials. Leave secrets out of this project.

The remote sharing commands call the server **sky** throughout the interface. These commands assume a Linux server you administer, SSH key access, and a matching storage layout. Enter a hostname or SSH alias in `magpie setup` to enable those commands. Your local folder names map to the remote shares `dj` and `albums`. Review the server helper and adapt its mount, group, API address and slskd configuration paths before installing it. The optional `magpie sky` tunnel assumes the specific container addresses in `src/main.rs`. A normal local library workflow works without a server.

### Share music from this Mac

**Files published with this command are available to other Soulseek users.** The two shares include supported audio in your singles and albums folders, including nested folders. Hidden entries, symlinks and non-audio extensions are skipped. File names, folder names and embedded tags remain intact. The Excluded tab applies to the acquisition queue only. Make sure each file is intended for sharing.

```sh
magpie share --status    # Check verified files, slskd counts and disk space
magpie share --dry-run   # Count new or changed files without uploading
magpie share             # Start or resume a one-way upload in this terminal
```

This uses SSH directly, so you can leave the dashboard tunnel closed. Magpie compares relative paths, file sizes and modification times to the second. It sends new and changed audio via rsync. After a successful upload, sky verifies SHA-256 hashes for the batch before making those files visible and requesting an index refresh. A replacement at the same path updates the shared copy. **Deleting or renaming a local track leaves its old copy on sky.** Nothing is automatically removed from sky. The command does not modify local music or Rekordbox.

### Review obsolete copies on sky

```sh
magpie share --reconcile           # Read-only comparison by relative path
magpie share --reconcile --apply   # Review in the terminal and choose removals
```

Both commands run separately from uploads. Check that both local folders are complete. A remote-only name may represent a rename, a file you removed locally, or your last copy. A possible move is a size and timestamp hint, not a content check. If desired, run `magpie share` to publish the new paths first, then review again.

The interactive command accepts a selection such as `1,4-6`, or `all`. Press Enter with no selection to cancel. Read the selected names and type the exact `REMOVE N` prompt to permanently delete those remote files. Magpie rechecks both inventories, and the sky helper validates paths, sizes and modification times under the upload lock. It removes only selected audio in the two shares, requests a rescan, then verifies removals on disk. Use `magpie share --status` to check slskd indexing. Local music, the download area and Rekordbox remain untouched. There is no automatic remote deletion.

Sky uses the `sky-music` volume at `/mnt/sky-music`. The server helper in [ops/magpie-share](ops/magpie-share) is installed as `/usr/local/sbin/magpie-share` and checks that the volume is mounted. The `.incoming` and `.partial` folders are private. Only `library` is mounted read-only in slskd at `/music`. Leave room for temporary uploads when the volume gets close to full.

## What gets imported

- The scanner checks your singles and albums folders recursively about every five seconds. New audio in either location is eligible even without a corresponding like or shared link. Save singles to the first folder and extracted album folders to the second. There is no need for date folders.
- Existing files missing from the Collection or from your selected playlist series start in **Review**. Leave them in **Downloaded** for review, approve individual tracks or approve a tagged album. Possible moves stay out of automatic imports. Use **Library → Moved** to inspect them and relocate them in Rekordbox.
- In live mode Magpie also checks your configured Downloads folder for files and folders created since the first inventory. A unique artist and title match can move a stable download into your singles folder. Magpie also checks long, distinctive titles where the artist credit moved into the title, or an untagged filename adds a tempo like `175bpm`. These matches require a duration within two seconds and preserve mix names.
- When multiple tracks in a dedicated subfolder share an album tag, a match moves the folder to your albums folder in one step. Artwork, PDFs and text files travel with it. Mixed or unfinished album folders stay in Downloads for review.
- Moves require the same filesystem and never overwrite existing files or merge folders. If the current Rekordbox scan already references a source track, Magpie leaves that track or its entire album in place. Earlier copies remain untouched. Unzip purchases manually unless they match an approved album ZIP as described above. For ambiguous, untagged or multi-disc releases, put the full extracted release in your albums folder yourself.
- Files must be stable across two scans. Magpie checks new audio for decoding errors and adds missing Collection entries. If you chose a playlist series, it fills the highest numbered playlist and creates the next one in the same folder at 1,000 entries. Tracks in earlier playlists in that series stay there.
- File identity and playlist membership drive imports. Discovery matching uses metadata, names and duration. It can miss aliases or confuse versions. Separate copies of the same recording can become separate Collection entries.

## Save to Magpie

Tap **Save to Magpie** in Shortcuts to type or paste a music URL, then tap **Done**. You can enter several links on separate lines. Using **Share → Save to Magpie** in your music app or browser skips the text prompt.

After signing the workflow below, open the resulting file and choose **Add Shortcut**. Enable iCloud Sync in Shortcuts on devices using the same Apple Account. If prompted, allow the Shortcut to save text files.

It extracts HTTP and HTTPS links from shared URLs, web pages or text. Each link goes into a separate randomly named `.txt` file in **iCloud Drive → Shortcuts → Magpie**. Existing files are never overwritten. Magpie deduplicates repeated links when it reads the folder. To check the inbox without SoundCloud or Rekordbox, run `magpie sync --local` and `magpie list`.

The [editable workflow source](ops/shortcuts/Save-to-Magpie.json) can be converted to a binary property list with `plutil` and signed with `shortcuts sign` on macOS. Magpie reads the files on sync and every five seconds while the dashboard is open and leaves them in place. Your Mac can be asleep when you save a link. Only synced, locally readable files are available to Magpie.

Apple Music, SoundCloud, YouTube, Bandcamp and Beatport links get a metadata lookup where available. For Bandcamp tracks and albums, Magpie reads the artist credit and title from the release page’s structured data. It uses yt-dlp as a fallback. The dashboard rechecks older Bandcamp links with missing artist credits and refreshes their offers. Use **e** for unsupported sites or a failed lookup. Shared URLs from different services can appear separately.

## Other commands

```sh
magpie prepare           # Refresh the inventory without importing
magpie sync              # Refresh public likes and the Shortcut folder
magpie sync --older      # Save up to 50 more public likes, newest first
magpie sync --limit 100  # Refresh the latest 100 likes without removing older ones
magpie sync --all        # Request a full public likes backfill
magpie sync --local      # Read only the Shortcut folder
magpie add URL           # Save a link from the command line
magpie inbox             # Browse all saved discoveries offline
magpie list              # Print all discoveries
```

Saved discoveries survive unlikes. The database is `~/Library/Application Support/Magpie/library.sqlite`. Use `--shortcuts DIRECTORY` for another input folder. **`--db PATH` only changes Magpie's own database.** Use `--preview` to protect the music folders and Rekordbox during testing.

## Library

Run `magpie library` for an offline check or press `l` on the dashboard. Magpie reads your current Rekordbox library and scans your singles and albums folders recursively. It skips hidden entries and symlinks. The newest files appear first by creation time, falling back to modification time. No SoundCloud or purchase history is required.

| View | What you see |
| --- | --- |
| Unimported | Files without a linked collection entry or a unique move candidate |
| Unlisted | Imported files with no regular playlist (playlist view only) |
| Elsewhere | Files in other regular playlists, including earlier ones in your series (playlist view only) |
| Moved | Possible matches for missing paths, with the old path and playlists shown for review |
| Filed | Files linked to the Collection, or to the target playlist if one is selected |

Use `--playlist` to check a specific playlist without changing your saved destination. Use **Tab** or the left and right arrows to switch groups. Press **/** to filter paths within the group, **Enter** to apply, and **Esc** to clear. Use **j/k** or the up and down arrows to select a file, **f** to reveal it in Finder, **r** to rescan, and **q** to go back. Each scan reads the current saved state.

```sh
magpie library --list                        # Print unimported files
magpie library --playlist 'all 2' --view unlisted  # Show tracks in no playlist
magpie library --playlist 'all 2'            # Check against another playlist
magpie library --json                        # Full scan, including playlist paths
```

Counts refer to files. Magpie checks both Rekordbox’s current path (`FolderPath`) and original local path (`OrgFolderPath`) by filesystem identity. It combines playlist memberships when multiple entries point to the same file. This lets it recognize the original even if Rekordbox uses a virtual path or a managed copy. Playlist membership alone does not verify export readiness. A separate copy or different encoding with no matching path can still appear as unimported. A missing path with one matching filename and byte size on each side is a possible move. Verify it before relocating. Smart playlists, deleted records, and streaming links do not count toward regular playlist membership.

## Build and test

Use stable Rust with Cargo on macOS. Put `yt-dlp`, `curl`, `ffmpeg`, `ffprobe` and `rekord-ripper` on PATH. Public SoundCloud discovery uses yt-dlp without login cookies. The Rust integration uses Rekord Ripper 2.1.0.

```sh
cargo test --release --locked
cargo clippy --release --all-targets --locked -- -D warnings
cargo build --release --locked
target/release/magpie --preview
```

Two additional tests exercise real database writes and are excluded from normal runs. They require a marked disposable home under `/private/tmp` and a copy of the Rekordbox database and playlist XML inside that home.
