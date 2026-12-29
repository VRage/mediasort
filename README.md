# mediasort

Cross-platform media organizer written in Rust: classify, rename and move movies, series, anime and music
using FileBot-compatible format expressions. Runs as CLI or as background folder watcher on
Windows, Linux, QNAP and Docker.

- Architecture: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- Format binding coverage: [docs/FORMAT-BINDINGS.md](docs/FORMAT-BINDINGS.md)
- Docker / QNAP: [docs/DOCKER-QNAP.md](docs/DOCKER-QNAP.md)

Status: early development. Music is named from the files' own tags (ID3, Vorbis comments, MP4 …).
Series episodes and movies are recognized from file names and looked up on
[TMDb](https://www.themoviedb.org) (free API key required, see *Settings*); media info is read with
`ffprobe` (FFmpeg must be installed) – only when the format uses a media binding (`vf`, `ac`, …),
since starting ffprobe for every file is slow on network shares. Files are planned in parallel, and
MusicBrainz is asked once per album (its track list) instead of once per track; its answers are
kept for a month in `cache/musicbrainz` next to the settings file, so a second preview asks nothing.
Music tags are read without the embedded pictures. In the web UI the preview list grows while the
files are looked up.

## Build

```powershell
cargo build --release
```

The binary is `target/release/mediasort` (`mediasort.exe` on Windows).

On GitHub, [`.github/workflows/build.yml`](.github/workflows/build.yml) tests every push and packs the
programs for Windows and the Raspberry Pi (64-bit) with a guide and an installer
([`packaging`](packaging)) into the artifact *mediasort* of the run. Pushing a tag makes a release of it:
`git tag v0.2.0 && git push origin v0.2.0`.

## Web UI

```powershell
.\target\release\mediasort.exe serve
```

Then open <http://127.0.0.1:8080>. Tabs:

- **Watcher**: the watched folders. *Add folder…* picks one in a folder dialog; every folder has
  its own options (*Options*): action (move, copy, hard link, test), check interval, how long a
  file must stay unchanged, *Treat as* (automatic, series, movie, music, photos, like in the Rename
  tab) and a *Format preset*, own series/movie/music/photo formats (empty = the preset or the
  Formats tab), the *Drive* for `{drive}` and, for photos, tags and what to remove (see Photos). Each folder can be started, stopped and
  removed on its own; below is the live activity log
- **Rename**: one or more folders/files (type, browse or drop them), choose automatic / series /
  movie, preview the new names, then move/copy/hard-link. The preview is grouped by source folder
  (collapsible, target folder in the group header, path parts colored by depth). Other files in the
  folders (cover.jpg, .nfo, .cue …) are listed too. Every row has a checkbox (and every group one for
  all of its rows): media files are ticked, other files are not, and only ticked rows are executed.
  Ticked other files move unchanged into the folder most media files of their folder go to. While applying, every
  row shows a progress bar (bytes copied when copying or moving to another drive or share). After a
  move, folders and files whose media files were all moved are removed from the input list.
  *Treat as* → *Custom format…* opens a format box for this run only: it starts with a saved format,
  bindings are inserted by a click, and the result for a file of the list (selectable; a sample
  while the list is empty) is shown while typing. *Files are* says whether they are series, movies,
  music or photos. After changing the format, *Preview* has to be clicked again before *Apply*.
  *Save as preset…* keeps the format under a name (`[[presets]]` in the config); presets appear
  under *Start from* and in the options of every watched folder.
  *Stop* next to *Preview* ends the lookup: files looked up so far keep their result and can be
  applied, the others are skipped as "not looked up"
- **Formats**: edit the series, movie, music and photo format with syntax check and live preview on sample
  files (German/English audio, part, subtitle), click bindings to insert them. Each format has a
  collapsible *Post-processing* list (see below): tick built-in steps, add, edit or delete own scripts.
  *Drives* lists target drives, one per line (e.g. `\\NAS\Movies` and `\\ExternDrive\Movies`).
  A format that starts with `{drive}` (`{drive}\Serien\{n}\…`) goes to the drive chosen per
  watched folder (*Options* → *Drive*) or in the Rename tab (*Drive*); the first one is the
  default. When the chosen drive cannot be reached (NAS off) or would keep less than *keep … GB
  free*, the file goes to the next drive of the list (shown as a note in the preview); with no
  drive available, files are skipped and the watcher tries them again later. CLI:
  `rename --drive <PATH>`, config: `[drives] paths = [...]`, `fallback`, `min_free_gb`
- **Settings**: language, translations, TMDb key, ffprobe, post-processing, UI password

`serve --watch` also starts the watched folders that are not stopped. By default the UI only listens on this
machine; `--listen 0.0.0.0:8080` opens it to the network – set a password first
(`config set web.password <PASSWORD>` or in the Settings tab).

`serve` listens on `web.listen` from the settings (default `127.0.0.1:8080`); `--listen` overrides it.
`#rename?path=D%3A%5CDownloads` in the address opens the Rename tab with that folder and previews it.

## Windows desktop app (tray icon, drag & drop, Explorer menu)

`mediasortw.exe` (built next to `mediasort.exe`) runs the web UI and the watcher in the background
with an icon in the notification area: blue while the watcher runs, grey when it is off. Tray menu:
*Open mediasort*, *Start/Stop watcher*, *Quit*; a click on the icon opens the window. Closing the
window keeps mediasort running in the tray. The watched folders start by themselves (except
stopped ones); *Stop watcher* in the tray pauses all of them until *Start watcher*.

- **Autostart:** put a shortcut to `mediasortw.exe` into `shell:startup` (instead of `mediasort serve`).
- **Drag & drop:** drop folders or video files onto the window; they are added to the Rename tab.
  (In a normal browser this cannot work: browsers do not tell a page where a dropped file lives.)
- **Single instance:** starting it again, or `mediasortw open <PATH>`, brings the running window to the
  front. With only `mediasort serve` running, the request opens in the browser instead.
- **Explorer context menu** (current user only, no admin rights):

  ```powershell
  .\target\release\mediasort.exe shell install
  ```

  Right-click a folder, the background of a folder, a video or an audio file → *mediasort* (on Windows 11 under
  *Show more options*):

  | Entry | What it does |
  |---|---|
  | Sort as series / movie / music / automatically | Console window: shows the plan, asks `Move N file(s)? [y/N]`, moves on `y` (`rename --as … --action move --confirm --pause`). Video files offer series/movie, audio files music |
  | Open in mediasort | Window with the folder on the Rename tab and the preview loaded |
  | Add to watcher | Adds the folder to the Watcher tab with the default options and starts watching it |

  `mediasort shell install --dry-run` prints the registry entries, `mediasort shell uninstall` removes
  them. Run `shell install` again after moving the exe files. A custom `--config FILE` is passed on to
  the menu entries.


## Try a format

Render a format for a sample episode (Avatar: The Last Airbender S01E01, 1080p, German + English audio):

```powershell
.\target\release\mediasort.exe preview --demo -F examples\series.format
```

Describe your own episode:

```powershell
.\target\release\mediasort.exe preview -f "{n} ({y})/{s00e00} - {t} [{vf} {hdr} {ac}]" --name Firefly --year 2002 -s 1 -e 2 -t "The Train Job" --video 3840x2160 --hdr DV --audio en:TrueHD:8 --audio de:AC3:6
```

Options: `--name-in de=NAME`, `--title-in de=TITLE`, `--part 1`, `--subtitle-lang de`, `--separator /`.
Blocks that stay empty (e.g. `{' CD'+pi}` without a part) are listed below the result.

Check a format for syntax errors:

```powershell
.\target\release\mediasort.exe check -f "{n} - {s00e00} - {t}"
```

## Settings

Settings live in a TOML file: `%APPDATA%\mediasort\config.toml` on Windows,
`~/.config/mediasort/config.toml` on Linux/QNAP/Docker, or wherever `MEDIASORT_CONFIG` / `--config FILE` points.

```powershell
.\target\release\mediasort.exe config init          # create a commented file with the defaults
.\target\release\mediasort.exe config path          # where is it?
.\target\release\mediasort.exe config show          # effective settings, API key masked
```

| Key | Default | Meaning |
|---|---|---|
| `general.language` | `en` | language of `{n}` and `{t}` |
| `general.localize` | `["de"]` | languages for `{localize.de.n}` / `{localize.de.t}` |
| `formats.series` | `{n} ({y})/Season {s.pad(2)}/{n} - {s00e00} - {t}` | series format, used when `rename` gets no `-f`/`-F` |
| `formats.movie` | `{n} ({y})/{n} ({y}){" CD"+pi}` | movie format, used when `rename` gets no `-m`/`-M` |
| `tmdb.api_key` | empty | TMDb v3 API key or v4 read access token |
| `rename.conflict` | `skip` | when the target exists: `skip`, `better` or `replace` (see *Existing files*) |
| `ffprobe.path` | `ffprobe` | ffprobe executable |

**TMDb key:** create a free account on themoviedb.org, then *Settings → API* and request a key.
Put it into the file with an editor (or `config set tmdb.api_key <KEY>` – note that this ends up in
your shell history). Without a key `rename` works offline: episode titles and translations stay empty.

Change other values with `config set`, e.g. `config set general.localize de,fr`.
For long formats edit the file directly (use single-quoted TOML strings `'...'` so backslashes stay as they are).

## More sources: TVDB and OMDb

- **TVDB** (`[tvdb] api_key`, `pin`): asked when TMDb does not know a series or has no episode under
  the numbers in the file name – specials (`S00E03`), anime numbered differently, absolute numbers.
  Episode titles come in the main language and every `localize` language, with air dates and
  TVDB/TMDb/IMDb ids. TMDb stays the first source; picking another match still uses TMDb ids.
  Without a TMDb key, TVDB alone names the series. TheTVDB gives project keys
  ([thetvdb.com/api-information](https://thetvdb.com/api-information)); user-supported keys also
  need your subscriber PIN ([thetvdb.com/subscribe](https://thetvdb.com/subscribe), about $12 a year).
- **OMDb** (`[omdb] api_key`, free at [omdbapi.com](https://www.omdbapi.com/apikey.aspx), 1000
  requests a day): the `nfo` step writes the IMDb rating and votes as Kodi `<ratings>` (IMDb as the
  default, TMDb second). A wrong key is reported; a used-up daily limit only leaves the rating out.

Both keys are optional and can be set in Settings.

## Music

Audio files (`mp3 flac m4a aac ogg oga opus wav aif aiff ape mpc wv`) are named from their own tags.
When album, year or track number is missing, mediasort completes them from
[MusicBrainz](https://musicbrainz.org) (free, no key): it prefers the original official studio album
and its first release year, unless the tags name another album. Files without tags are looked up by
their name (`03 - Queen - Bohemian Rhapsody.mp3` → artist and title); without a match they are
skipped. Tags always win over MusicBrainz; the files themselves are not changed. MusicBrainz allows
one request per second, so the first preview of a large untagged folder takes a while. Turn it off
in Settings (`musicbrainz.enabled = false`); `--offline` skips it too.

**Recognize by sound (AcoustID):** with an AcoustID key (free:
[acoustid.org/new-application](https://acoustid.org/new-application), Settings → AcoustID key or
`[acoustid] api_key`), files whose tags name no artist and title are recognized by an audio
fingerprint first – also `track01.mp3` or files with wrong names – and then completed from
MusicBrainz. The fingerprint (Chromaprint, the same as `fpcalc`) is computed by mediasort itself
from the first two minutes; no extra program is needed. Unknown sounds fall back to the file name.
Supported: MP3, FLAC, AAC/M4A, ALAC, Ogg Vorbis, WAV (not Opus, WMA, APE).

Albums with several discs: `{medium}` is the disc number, `{mediumCount}` the number of discs.
When several tracks of an album share a number but the tags have no disc numbers (common for
downloads), mediasort takes the discs from the album's track list on MusicBrainz – matched by track
number and title – or warns when it cannot. A folder per disc only when there is more than one:

```
{n}/{album} ({y}){mediumCount > 1 ? '/CD' + medium : ''}/{pi.pad(2)} - {t}
```
Format `formats.music` (Formats tab, or `--music-format EXPR` / `--music-format-file FILE`), default:

```
{n}/{album}{" ("+y+")"}/{pi.pad(2)+" - "}{t}
```

→ `Queen/A Night at the Opera (1975)/11 - Bohemian Rhapsody.flac`. Bindings: `n` (album artist, else
artist), `artist`, `albumArtist`, `album`, `t`, `pi` (track), `pn` (track count), `medium` (disc),
`mediumCount`, `y`, `genre`, plus the media bindings from ffprobe (`ac`, `channels`, …) and the file
bindings. Empty folder parts (no album tag) are left out. `rename --as music` sorts only music.

## Photos

*Treat as: Photos* (Rename tab, watched folders, `rename --as photo`) sorts pictures (JPEG, HEIC,
PNG, WebP, TIFF, RAW …) and phone videos by when they were taken – nothing else. The date comes from
EXIF (`DateTimeOriginal`) or the date an iPhone writes into its videos, else from the file name
(`IMG_20240517_140322.jpg`, `PXL_…`, `IMG-20240517-WA0001.jpg`,
`Screenshot_2024-05-17-14-03-22.png`), else from the recording time of an MP4/MOV video (stored in
UTC and converted to the time zone of the computer; in Docker set `TZ`), else from the time the file
was changed (the preview warns). Format `formats.photo` (Formats tab, or `--photo-format EXPR`), default:

```
{y}/{y}-{month.pad(2)}/{date} {time}
```

→ `2024/2024-05/2024-05-17 14-03-22.heic`. Bindings: `y` `month` `monthName` (in the metadata
language: `Mai`) `day` `hour` `minute` `second` `date` (`2024-05-17`) `time` (`14-03-22`), `camera`
(`Apple iPhone 15 Pro`), `make` `model` `lens` `width` `height` `iso` `focal` (mm), `gps`
(`48.13715,11.57612`), `tags`, `type` (`Photo`/`Video`), `dateSource` (`exif`, `name`, `file`),
`event` `eventEnd` `eventTime` `burst` `burstIndex` (below) and the file bindings (`fn`, `ext`,
`drive`).

**Events**: photos and videos of a run belong together until none was taken for
`photos.event_gap_hours` (4). `{event}` is the day the event began (`2024-05-17`, also for photos
after midnight), `{eventEnd}` its last day, `{eventTime}` when it began (`10-30-00`; tells two
events of one day apart). **Bursts**: three or more photos of one camera, each within a second of
the one before. `{burst}` is the time of the first (`14-03-22`), `{burstIndex}` the number of the
photo; both are empty for other photos:

```
{y}/{event}/{"Burst "+burst+"/"}{date} {time}
```

Only the files of one run are compared: photos added to an event later (or found by a watched folder
in a later check) start a new one.

- Files of a folder with the same name follow the photo and keep their extension: the video of a
  Live Photo (`IMG_1234.HEIC` + `IMG_1234.MOV`), `.aae` and `.xmp` files (also `IMG_1234.JPG.xmp`)
  and a RAW next to its JPEG.
- Two photos of the same second get a number (`2024-05-17 14-03-22 (2).jpg`). A photo whose target
  already exists with the same size is skipped as already sorted; a different file there gives a
  number too (`rename.conflict` does not apply to photos).
- **Add tags**: keywords written into every renamed photo (Windows Explorer “Tags”, EXIF
  `XPKeywords`); existing ones stay. **Remove location**: deletes the GPS position and place names
  from EXIF, XMP and IPTC, from `.xmp` files and from MP4/MOV videos (also those inside motion
  photos). Tracks with positions (GoPro, dash cams) cannot be removed; the report names these files.
  Keywords and titles are not searched for places. **Remove private
  data**: deletes serial numbers, owner, maker notes, software, comments – date, camera, lens,
  exposure, orientation and keywords stay. These are written after Move or Copy into the new file
  (JPEG, HEIC/AVIF, PNG, WebP, TIFF, JXL; RAW files and other videos are left alone), never with hard links
  (they share the data with the original); the file keeps its time stamp. On the command line:
  `--photo-tags "Urlaub, Familie" --remove-location --remove-private`.
- Undo restores moved photos exactly, with the metadata that was removed: the replaced bytes (a few
  KB per file) are kept for 90 days in `photo-originals` next to the settings file. This folder
  therefore contains the removed positions; delete it to forget them.
- Photos have their own post-processing list, e.g. *Set air / release date* gives the files the day they were
  taken.

## Anime

Anime-style names – an absolute episode number and no season, like
`[SubsPlease] Frieren - 12 (1080p).mkv` – are looked up on TMDb by default (episode titles,
absolute numbers mapped to seasons). With `anime.source = "anilist"` (Settings → Anime names) they
are looked up on [AniList](https://anilist.co) first – free, no key:

- `{n}` is the romaji title (`Sousou no Frieren`), or the English one with `anime.title = "english"`;
  `{localize.en.n}` and `{localize.ja.n}` give the English and native titles
- `{anilistid}` and `{malid}` (MyAnimeList); `{anime}` is true
- each AniList entry is one season: `{e}` and `{absolute}` are the number from the file name, `{s}` is 1
- AniList has no episode titles: `{t}` stays empty

```
/anime/{n} ({y})/{n} - {absolute.pad(2)}{" - "+t}
```

→ `/anime/Sousou no Frieren (2023)/Sousou no Frieren - 12.mkv`. Anime AniList does not know, and
names with a season (`S01E12`), go to TMDb as before. Picking another match uses TMDb.

## Post-processing

After a move/copy/hard-link (never in test mode) mediasort runs the steps ticked for the kind of
the renamed files – series, movie, music and photos each have their own list (Formats tab, or
`[postprocess]` in the settings). It runs after the Rename tab's Apply, `rename` and the watcher.

- **Create playlist** (`playlist`): `<folder>.m3u` in every target folder, listing all its audio files
  (video files for series and movies), also those of earlier runs
- **Update time stamp** (`touch`): sets the modification time of the new files to now
- **Download subtitles** (`subtitles`, series and movies): subtitles from
  [OpenSubtitles](https://www.opensubtitles.com) in the languages of `[subtitles] languages`
  (Settings → Subtitles, default German and English), saved as `<video name>.de.srt`. A subtitle
  made for exactly this file (same hash) wins, then the most downloaded one; machine translations
  only when there is nothing else. Languages that already have a subtitle next to the video
  (`.de.srt`, `.ger.srt`, `.deu.forced.srt` …) are skipped. Needs an API key from
  [opensubtitles.com/consumers](https://www.opensubtitles.com/en/consumers); with username and
  password the downloads count against the account's daily quota. When the quota is used up the
  step stops and says so.
- **Download artwork** (`artwork`, series and movies, needs a TMDb key): `poster.jpg` and
  `fanart.jpg` into the movie folder or the series folder (the folder above `Season 01`, `Staffel 1`,
  `S01`, `Specials`)
- **Write NFO** (`nfo`, series and movies, needs a TMDb key): `tvshow.nfo` in the series folder,
  `<video name>.nfo` next to each movie file – title, original title, year, plot, genres, rating and
  TMDb/IMDb/TVDB ids in the Kodi format, also read by Jellyfin and Emby. Episodes get no NFO (media
  servers look them up by the show). Existing pictures and NFO files are never replaced; undo
  removes the ones mediasort wrote
- **Create web link** (`url`, series and movies): `<folder>.url` in the movie or series folder, a
  shortcut to the TMDb page
- **Set air / release date** (`date`): the modification time of an episode becomes its air date, of
  a movie its release date (from TMDb; files without a known date are left alone)
- **Set permissions** (`chmod`, Linux, NAS, Docker): sets the permissions of the new files and of
  the files the steps before created to `[chmod] mode` (default `664`); no effect on Windows
- **Clean up source folders** (`clean`, after moving): deletes what a release leaves in its old
  folder – NFO, text, pictures, links, checksums (`.sfv`, `.md5`, `.srr`, `.par2` …), `Thumbs.db`,
  sample videos – and removes the folder. A folder that still holds anything else (another video,
  subtitles, archives, documents) stays untouched. Deleted files cannot be restored by undo
- **Remove empty folders** (`prune`, after moving): removes the old folders that became empty
- **Refresh media server** (`refresh`): asks Jellyfin / Emby (`POST /Library/Refresh`), Plex (all
  sections) and Kodi (`VideoLibrary.Scan`, `AudioLibrary.Scan` for music) to scan their libraries –
  once per apply, whichever kinds were renamed. Set them up in Settings → Post-processing or:

```toml
[refresh]
jellyfin_url = "http://localhost:8096"   # Jellyfin or Emby
jellyfin_key = "…"                       # Dashboard → API Keys
plex_url = "http://localhost:32400"
plex_token = "…"                         # X-Plex-Token
kodi_url = "http://localhost:8080"       # Kodi: Settings → Services → Control
kodi_user = "kodi"
kodi_password = "…"
```

`clean` and `prune` only work below the folders a run started from – the folders or files given to
Rename / `rename` and the watch folders. Those folders themselves (and everything above them) are
never removed, nor any folder files were renamed into.

- **Own scripts**: run on PowerShell (Windows) or `sh` (Linux, Docker) once per apply. They get
  `MEDIASORT_FILES` and `MEDIASORT_FOLDERS` (one path per line), `MEDIASORT_KIND`
  (`series`/`movie`/`music`) and `MEDIASORT_ACTION`. A script that fails (error, exit code) is
  reported; the renamed files stay. Scripts are shared by all kinds, tick them where they should run.

```toml
[postprocess]
series = ["nfo", "artwork", "date", "clean", "refresh"]
music = ["playlist", "Notify me"]

[[postprocess.scripts]]
name = "Notify me"
command = 'Write-Output "renamed: $env:MEDIASORT_FILES"'
```

Whoever can open the web UI can edit and run these scripts – keep the UI on localhost or set a password.

## Wrong match? Pick another one

In the Rename preview every folder shows what its files were matched with – e.g. `Series Dark (2017) ✎`,
or `Inception (2010): no match` in orange. Click it to search TMDb for the title (and year) yourself,
or enter a TMDb ID directly (the number in `themoviedb.org/tv/70523-dark`). The preview is redone
with that series or movie for all files with the same title. Needs a TMDb API key.

## Change names in the preview

Not every name has to come out of the format as it is. In the Rename preview, ✎ next to a file, ✎ in
the line of a folder (all its files) or *Edit selected…* (all ticked files) opens a dialog with

- the **bindings** the format uses and the values they have for the file – `{albumArtist}`, `{y}`,
  `{s}`, `{e}`, `{t}` …; more under *More bindings*. What is made from a binding follows: a new `{s}`
  also changes `{s00e00}`. An empty field leaves the binding undefined. With several files, a field
  that differs shows *(various)* and stays as it is until you type something.
- the **file name** (single files; the extension stays) and the **folder**. A folder without a drive
  or leading slash is relative to the folder of the file, like in a format.

The result is shown while typing; nothing is looked up again. Changed files are marked *edited*; ↺
takes back one field and *Reset all* everything. The changes stay when you click *Preview* again or
pick another match, until the file is moved or copied or the page is reloaded.

- Subtitles follow their video and the parts of a photo (RAW, Live Photo, `.xmp`) follow the photo,
  with a typed name too: `My name.mkv` gets `My name.de.srt`. Changes of their own win.
- Files that were skipped because they were not recognized can be filled in (or just named) here.
- **Music tags:** with *Also write changed values into the tags of the music files* (on by default)
  the values you changed are written into the file too, after it was moved or copied – only those, in
  the tag format the file has (ID3, Vorbis comments, MP4, APE); covers and all other tags stay. An
  emptied field is removed. When an artist or album artist changes, its sort name and artist list
  (`ALBUMARTISTS` …) are removed, because players may prefer them. When the name is right already,
  only the tags are written (action *Move*). Hard links are not changed: they share their data with
  the original. *Undo* puts the old tags back; they are kept for 90 days in `music-originals` next to
  the settings file.

## History and undo

Every move, copy and hard link – from the Rename tab, the watcher and `rename` – is saved as one
run in `history.jsonl` next to the settings file. Undo a run in the *History* tab, with *Undo this
run* right after Apply, or on the command line:

```powershell
.\target\release\mediasort.exe history --files
.\target\release\mediasort.exe undo            # the latest run; or: undo <ID>, --yes skips the question
```

Undo moves files back; copies and hard links are deleted, but only while the original still
exists. Files that came back in the meantime are never overwritten. Folders mediasort created and
playlists from post-processing are removed again (folders only when empty). Script effects
(e.g. a library refresh) are not undone.

## Existing files

What happens when the target already exists is set in *Settings → Renaming* (`rename.conflict`),
or per call with `rename --conflict`:

- `skip` (default): the existing file stays, the new one is skipped – already in the preview.
- `better`: the new file replaces the existing one only when it has a better quality, compared
  in this order: resolution, HDR (Dolby Vision > HDR10+ > HDR10 > HLG), video codec
  (AV1 > HEVC > VP9 > H.264), bit depth, audio (lossless > EAC3 > DTS > AC3 > AAC > MP3),
  channels, then file size. Both files are read with ffprobe; the preview shows both qualities.
- `replace`: the new file always replaces the existing one.

Replaced files are never deleted: they move into a `.mediasort-replaced` folder next to them (on
the same drive, so it is instant). Undo moves the new file back and puts the old one in its place
again. Empty the `.mediasort-replaced` folders yourself once you are happy. Other files (cover,
.nfo) are only replaced with `replace`.

## Archives (RAR, ZIP, 7z, tar)

Archives in the input or watch folders – or given directly, also by drag & drop or the Explorer
menu (*Sort automatically* on a `.rar`/`.zip`/`.7z`/`.tar.gz` …) – are treated like folders: their media files
are recognized and planned like any other file, without unpacking the archive first. The preview
shows them as `Show.S01.rar\Show.S01E01.mkv`; on `move`, `copy` or `hardlink` each file is unpacked
straight to its new place (under a temporary `.mediasort-part` name until it is complete).

- RAR is read with the built-in unrar library, also split archives (`.part1.rar …`, `.rar` +
  `.r00 …`); only the first volume is planned, the others are hidden. ZIP and 7z are built in too,
  as are tar archives: `.tar`, `.tar.gz`/`.tgz`, `.tar.bz2`/`.tbz2`, `.tar.xz`/`.txz`, `.tar.zst`.
  A tar has no table of contents, so a compressed one is read through once to list it and again
  up to each file – fine for a season pack, slow for very large ones. Encrypted archives are not
  supported.
- For the media info (`{vf}`, `{hdr}` …) only the first 64 MB of a video are unpacked to a temporary
  folder; music files are unpacked there in full for their tags and AcoustID.
- A relative format renames next to the archive.
- The archive stays as it is (torrents keep seeding). With `archives.delete = true`
  (*Settings → Look into archives / Delete archives after moving*) it is deleted with all its volumes
  after a move, once every media file in it was unpacked; post-processing reports it as `archive`.
- The watcher waits until all volumes stopped changing. Undo deletes the unpacked files while the
  archive still exists.
- **Samples** (`sample` or `samples` as a word in the file name or in a folder inside the archive)
  are left out: they are never planned or unpacked.
- **Archives inside archives** (e.g. a split RAR inside a tar) cannot be read in place. Their files
  (all volumes) are unpacked into a folder next to the outer archive, named like it without the
  extension (`Film.tar` → `Film\`), and then read like any other archive. The watcher does this by
  itself once the outer archive stopped changing (not with the action `test`); the Rename tab shows
  a hint with *Unpack inner archives*, which unpacks them and previews the folder. With
  `archives.delete = true` the outer archive and that folder are deleted too, once the archives in
  it were deleted after a move.
- `archives.enabled = false` turns this off.

## Rename files

Test mode is the default – it only shows what would happen:

```powershell
.\target\release\mediasort.exe rename D:\Downloads -F examples\series.format
```

Apply with `--action move` (or `copy`, `hardlink`). Folders are searched recursively; subtitles
(`Show.S01E01.de.srt`) are renamed with their video's media info and `{lang}`.
Files with an episode marker (`S01E02`, `1x02`, anime `- 12`) use the series format, everything with
a title plus year or release tag (`Inception.2010.1080p.mkv`) the movie format (`-m EXPR` / `-M FILE`).
Names without either (`holiday.mp4`) are skipped. Without `-f`/`-F` resp. `-m`/`-M` the formats from the
settings are used. Movie bindings: `n y ny id tmdbid imdbid collection localize.<lang>.n` plus all
media and file bindings (`vf hdr ac audioLanguages pi lang` …).
Options: `--explain` (list empty blocks), `--no-media-info`, `--ffprobe PATH`, `--offline` (no TMDb).
`--as series|movie|music|photo` only sorts that kind (default `auto`; photos only with `photo`). `--confirm` shows the plan and asks before
moving; `--pause` waits for Enter at the end (used by the Explorer menu).
Existing target files are never overwritten.

## Watch folders

`watch` runs until stopped (Ctrl+C) and renames new files in the background:

```powershell
.\target\release\mediasort.exe watch D:\Downloads --action move
```

Every `interval` seconds the folders are checked. A file is renamed once its size and modification
time stayed the same for `settle` seconds, so downloads in progress are left alone; a video waits for
its subtitles and vice versa. Each file is handled once (unless it is replaced). Polling is used
instead of file system events because it works the same on local disks, SMB/NFS shares (QNAP)
and Docker volumes.

Without folder arguments the folders of the Watcher tab are used (stopped ones are left out),
each with its own options, so a service only needs `mediasort watch`. They are stored as
`[[watchers]]` in the settings file:

```toml
[[watchers]]
folder = 'D:\Downloads'
enabled = true          # false = stopped
action = "move"         # move, copy, hardlink or test
interval = 30           # seconds between two checks
settle = 60             # seconds a file must stay unchanged (download finished)
kind = "auto"           # auto, series, movie, music or photo
series_format = ""      # empty = formats.series (same for movie_format, music_format, photo_format)
photo_tags = ""         # photo mode: keywords added to every photo, comma-separated
remove_location = false # photo mode: remove the GPS position
remove_private = false  # photo mode: remove serial numbers, owner, maker notes …
```

`config add-folder D:\Incoming` adds one folder with these defaults (duplicates are ignored). An
old `[watch]` table (`folders`, `action`, `interval`, `settle`) is still read and turned into
`[[watchers]]` the first time a folder is changed.
The watched folders of `mediasortw` and `serve` check the settings file before each check: changed
settings (their options, formats, post-processing such as `refresh`, keys …) are used from the next
check on, without a restart.

Options: the same as `rename` (`-f/-F`, `-m/-M`, `--offline`, `--no-media-info`, `--explain`) plus
`--action`, `--interval SECONDS`, `--settle SECONDS` (these override the options of every folder) and `--once` (check once and exit, no settle wait –
for scheduled tasks when no downloads are running).

Ctrl+C (or `docker stop`) lets the watcher finish the current file before it exits. Without a
settings file `watch` refuses to start (unless both formats are given), so it never renames with the
built-in defaults.

For Docker and QNAP see [docs/DOCKER-QNAP.md](docs/DOCKER-QNAP.md).

**Windows PowerShell 5.1:** double quotes inside an argument are stripped when calling programs.
For formats containing `"` use a file (`-F my.format`) or single quotes inside the expression (`{'_'+vf}`).

## License

[MIT](LICENSE). The UnRAR code for RAR archives and the libraries have their own licenses, see
[THIRD-PARTY.md](THIRD-PARTY.md).
