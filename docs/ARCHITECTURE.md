# mediasort – Architecture

mediasort classifies, renames and moves movie, series, anime and music files.
It runs on Windows, Linux, QNAP (TS-253D = Intel Celeron J4125, x86_64) and in Docker,
either as a one-shot CLI or as a background daemon that watches folders.

## Style: Hexagonal architecture (Ports & Adapters)

The Rust equivalent of the C# "MVVM + interfaces + DI" approach:

| C# concept            | mediasort                                                    |
|-----------------------|--------------------------------------------------------------|
| Interface             | `trait` (a *port*), defined in `application::ports`          |
| Implementation        | struct implementing the trait (an *adapter*), in `providers`/`infra` |
| ViewModel / Service   | use case in `application`, UI-agnostic                       |
| View                  | `cli`, `daemon`, later `web` – thin, only calls use cases    |
| DI container          | constructor injection (`Arc<dyn Port>`) in each binary's composition root |
| Moq                   | hand-written fakes implementing the port traits              |

Dependencies always point **inwards**:

```
   cli ──────┬──── web                  (presentation: CLI commands, JSON API + single-page UI)
             ▼
         bootstrap                      (composition root: settings → adapters → use cases)
             │
            application                 (use cases, orchestration)
                 │
                 ▼
              domain  ◄── format, parser (pure logic, no I/O)
                 ▲
   providers ────┘  infra               (adapters: HTTP APIs, file system, ffprobe, watcher, config)
```

`domain`, `format` and `parser` never do I/O. That keeps them fully unit-testable and fast.

The **ports** (traits the use cases depend on) live in `mediasort-application::ports`:
`FileSystem`, `Clock`, `ReleaseParser`, `MediaInspector`, `EpisodeResolver`, `MovieResolver`. Use cases receive them as
`Arc<dyn Port>` in their constructor; tests inject in-memory fakes (`application::testing`).

Adapters may have ports of their own: the providers talk HTTP only through
`providers::http::HttpClient` (real implementation: `UreqHttpClient`, rustls). `TmdbEpisodeResolver`
and `TmdbMovieResolver` implement `EpisodeResolver` / `MovieResolver` on top of a shared `TmdbClient`.
The CLI picks them when `tmdb.api_key` is set, otherwise the offline `ParsedNameResolver` (implements both).

`RenameService` identifies each file (episode → series format, movie → movie format, else skipped)
and renders it with `episode_bindings` or `movie_bindings`; both reuse the media and file binding sources.

`WatchService` (application) wraps `RenameService`: each `tick` lists the watched folders, keeps
files whose `FileStat` (size, mtime) changed as pending, and renames those that stayed unchanged for
the settle time (time from the `Clock` port, so tests use a manual clock). The CLI `watch` command
only loops `tick` + sleep and prints the events.

`PostProcessor` (application) runs after `execute`: it groups the `Done` results by the `Category`
the plan recorded for each file (series, movie, music) and runs that category's steps – built-in
playlist/time stamp through the `FileSystem` port, user scripts through the `ScriptRunner` port
(infra: `ShellScriptRunner`, PowerShell via a temporary .ps1 on Windows, `sh -c` elsewhere).
CLI, web apply and both watchers call it with the plan items and results.

`HistoryService` (application) records each executed run through the `HistoryStore` port
(infra: `JsonlHistoryStore`, append-only `history.jsonl`): the files, the folders the run created
(`missing_dirs` before executing) and files post-processing generated. `undo` reverses a run with
the `FileSystem` port and appends an undo record. `WatchService` records and post-processes each
check itself (`with_history`, `with_post`).

Settings (`infra::settings`, TOML) are read by the composition root only; use cases get plain values.

## Crates

| Crate                 | Responsibility |
|-----------------------|----------------|
| `mediasort-domain`    | Media models (Movie, Episode, Series, Track, MediaInfo, ReleaseInfo, Language …) |
| `mediasort-format`    | FileBot-compatible format expression engine: lexer → parser (AST) → evaluator over a `Bindings` trait |
| `mediasort-parser`    | Release-name parsing (`Show.S01E02.1080p.x265-GRP` → title, season, episode, vf, vc, group …) |
| `mediasort-application` | Ports and use cases: preview, rename (collect → parse → resolve → inspect → render → plan → execute test/move/copy/hardlink), post-processing |
| `mediasort-providers` | Metadata adapters: TMDb, TVDB, OMDb, AniDB/AniList, MusicBrainz, … (free APIs, keys via settings) |
| `mediasort-infra`     | Local file system, system clock, `ffprobe` media inspector, music tags (lofty), shell script runner, settings (TOML) |
| `mediasort-bootstrap` | Composition root shared by CLI and web: builds `RenameService` from settings + overrides |
| `mediasort-web`       | `mediasort serve`: axum JSON API (thin handlers over the use cases) + embedded HTML/JS/CSS front end; watcher on a background thread with an activity log |
| `mediasort-cli`       | `mediasort rename|watch|serve|preview|check|config|shell` (`shell`: Explorer context menu in `HKCU\Software\Classes`) |
| `mediasort-desktop`   | `mediasortw.exe` (Windows): tray icon (tray-icon), WebView2 window (tao + wry) with native drag & drop, single instance. Runs the web server in-process; later starts forward `open`/`watch-add` over HTTP (`/api/open`, `/api/watch/folders`). Platform-independent parts (arguments, instance client, icon) are in its library and unit-tested |

## Format engine

FileBot uses Groovy. mediasort implements its own small expression language that covers
what real-world FileBot formats use:

- `{binding}` blocks; a block whose expression fails (missing value) renders as empty — FileBot semantics,
  which makes `{' CD'+pi}` disappear when there is no part index
- string literals `'…'` / `"…"` with `$var` / `${expr}` interpolation in double quotes
- property access (`audio.language`, `localize.de.n`), indexing (`genres[0]`)
- method calls (`n.space('.')`, `e.pad(2)`), closures for `any{…}{…}` / `allOf{…}`
- operators: `+`, `==`, `!=`, `=~` (regex find), `&&`, `||`, `!`, ternary `?:`, elvis `?:`
- regex literals `/…/`
- all string/number/list functions of the FileBot function reference

See `FORMAT-BINDINGS.md` for the coverage tracker.

## Testing

TDD: red → green → refactor, one commit per cycle.
Unit tests live next to the code (`#[cfg(test)] mod tests`). Adapters that talk HTTP are tested
with a fake `HttpClient` (canned JSON per request) and the `ureq` adapter against a local
`TcpListener`, never the real internet.
