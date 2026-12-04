# mediasort – Architecture

mediasort classifies, renames and moves movie, series, anime and music files.
It runs on Windows, Linux, QNAP (TS-253D = Intel Celeron J4125, x86_64) and in Docker,
either as a one-shot CLI or as a background daemon that watches folders.

## Style: Hexagonal architecture (Ports & Adapters)

The Rust equivalent of the C# "MVVM + interfaces + DI" approach:

| C# concept            | mediasort                                                    |
|-----------------------|--------------------------------------------------------------|
| Interface             | `trait` (a *port*), defined in `domain`                      |
| Implementation        | struct implementing the trait (an *adapter*), in `providers`/`infra` |
| ViewModel / Service   | use case in `application`, UI-agnostic                       |
| View                  | `cli`, `daemon`, later `web` – thin, only calls use cases    |
| DI container          | constructor injection (`Box<dyn Port>` / generics) in each binary's `main` (composition root) |
| Moq                   | `mockall` (`#[automock]` on port traits)                     |

Dependencies always point **inwards**:

```
   cli ─┐   daemon ─┐   web ─┐          (presentation / composition roots)
        ▼           ▼        ▼
            application                 (use cases, orchestration)
                 │
                 ▼
              domain  ◄── format, parser (pure logic, no I/O)
                 ▲
   providers ────┘  infra               (adapters: HTTP APIs, file system, ffprobe, watcher, config)
```

`domain`, `format` and `parser` never do I/O. That keeps them fully unit-testable and fast.

The **ports** (traits the use cases depend on) live in `mediasort-application::ports`:
`FileSystem`, `ReleaseParser`, `MediaInspector`, `EpisodeResolver`. Use cases receive them as
`Arc<dyn Port>` in their constructor; tests inject in-memory fakes (`application::testing`).

## Crates

| Crate                 | Responsibility |
|-----------------------|----------------|
| `mediasort-domain`    | Media models (Movie, Episode, Series, MediaInfo, ReleaseInfo, Language …) |
| `mediasort-format`    | FileBot-compatible format expression engine: lexer → parser (AST) → evaluator over a `Bindings` trait |
| `mediasort-parser`    | Release-name parsing (`Show.S01E02.1080p.x265-GRP` → title, season, episode, vf, vc, group …) |
| `mediasort-application` | Ports and use cases: preview, rename (collect → parse → resolve → inspect → render → plan → execute test/move/copy/hardlink) |
| `mediasort-providers` | Metadata adapters: TMDb, TVDB, OMDb, AniDB/AniList, MusicBrainz, … (free APIs, keys via settings) |
| `mediasort-infra`     | File system ops, folder watcher (`notify`), `ffprobe` media inspector, settings (TOML) |
| `mediasort-cli`       | `mediasort rename …`, `mediasort watch …`, `mediasort config …` |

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
Unit tests live next to the code (`#[cfg(test)] mod tests`); adapters that talk HTTP are tested
against `wiremock`, never the real internet.
