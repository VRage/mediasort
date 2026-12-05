# mediasort

Cross-platform media organizer written in Rust: classify, rename and move movies, series, anime and music
using FileBot-compatible format expressions. Runs as CLI or as background folder watcher on
Windows, Linux, QNAP and Docker.

- Architecture: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- Format binding coverage: [docs/FORMAT-BINDINGS.md](docs/FORMAT-BINDINGS.md)

Status: early development. Series episodes and movies are recognized from file names and looked up on
[TMDb](https://www.themoviedb.org) (free API key required, see *Settings*); media info is read with
`ffprobe` (FFmpeg must be installed).

## Build

```powershell
cargo build --release
```

The binary is `target/release/mediasort` (`mediasort.exe` on Windows).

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
.	arget
elease\mediasort.exe config init          # create a commented file with the defaults
.	arget
elease\mediasort.exe config path          # where is it?
.	arget
elease\mediasort.exe config show          # effective settings, API key masked
```

| Key | Default | Meaning |
|---|---|---|
| `general.language` | `en` | language of `{n}` and `{t}` |
| `general.localize` | `["de"]` | languages for `{localize.de.n}` / `{localize.de.t}` |
| `formats.series` | `{n} ({y})/Season {s.pad(2)}/{n} - {s00e00} - {t}` | series format, used when `rename` gets no `-f`/`-F` |
| `formats.movie` | `{n} ({y})/{n} ({y}){" CD"+pi}` | movie format, used when `rename` gets no `-m`/`-M` |
| `tmdb.api_key` | empty | TMDb v3 API key or v4 read access token |
| `ffprobe.path` | `ffprobe` | ffprobe executable |

**TMDb key:** create a free account on themoviedb.org, then *Settings → API* and request a key.
Put it into the file with an editor (or `config set tmdb.api_key <KEY>` – note that this ends up in
your shell history). Without a key `rename` works offline: episode titles and translations stay empty.

Change other values with `config set`, e.g. `config set general.localize de,fr`.
For long formats edit the file directly (use single-quoted TOML strings `'...'` so backslashes stay as they are).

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
Existing target files are never overwritten.

**Windows PowerShell 5.1:** double quotes inside an argument are stripped when calling programs.
For formats containing `"` use a file (`-F my.format`) or single quotes inside the expression (`{'_'+vf}`).
