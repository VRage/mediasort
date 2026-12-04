# mediasort

Cross-platform media organizer written in Rust: classify, rename and move movies, series, anime and music
using FileBot-compatible format expressions. Runs as CLI or as background folder watcher on
Windows, Linux, QNAP and Docker.

- Architecture: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- Format binding coverage: [docs/FORMAT-BINDINGS.md](docs/FORMAT-BINDINGS.md)

Status: early development. Episodes are recognized from file names (offline, no online database yet);
media info is read with `ffprobe` (FFmpeg must be installed).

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

## Rename files

Test mode is the default – it only shows what would happen:

```powershell
.\target\release\mediasort.exe rename D:\Downloads -F examples\series.format
```

Apply with `--action move` (or `copy`, `hardlink`). Folders are searched recursively; subtitles
(`Show.S01E01.de.srt`) are renamed with their video's media info and `{lang}`.
Options: `--explain` (list empty blocks), `--no-media-info`, `--ffprobe PATH`.
Existing target files are never overwritten.

**Windows PowerShell 5.1:** double quotes inside an argument are stripped when calling programs.
For formats containing `"` use a file (`-F my.format`) or single quotes inside the expression (`{'_'+vf}`).
