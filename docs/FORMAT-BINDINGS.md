# Format binding coverage

Spec source: FileBot binding & function reference (https://www.filebot.net/naming.html).
Status: ☐ planned · ◐ partial · ☑ done (with tests)

## Priority 1 – used by the owner's series format

```
\\NAS\Movies\Serien/{ audio.language =~ /de/ ? localize.de.n : n } ({y})/{'Season '+s00}/{ audio.language =~ /de/ ? localize.de.n : n } ({y}){' CD'+pi}{'.'+lang} {s00e00}-{ audio.language =~ /de/ ? localize.de.t : t }{"_"+audioLanguages.ISO3}{"_"+vf}{"_"+hdr}{"_"+ac}
```

Note: `s00` is not an official binding; FileBot resolves it to a missing value, so `{'Season '+s00}`
is empty there. mediasort supports it as the zero-padded season (`01`), plus `s.pad(2)`.

| Binding | Meaning | Status |
|---|---|---|
| n | series / movie name | ☑ |
| y | year | ☑ |
| s, s00 | season (raw / padded) | ☑ |
| s00e00 | S01E02 | ☑ |
| t | episode title | ☑ |
| pi | part index | ☑ |
| lang | subtitle language | ☑ |
| localize.<lang>.n / .t | localized name / title | ☑ |
| audio (stream list, `.language` spreads) | audio streams | ☑ |
| audioLanguages (`.ISO3`) | audio languages | ☑ |
| vf | 1080p / 2160p … | ☑ |
| hdr | HDR10 / Dolby Vision … | ☑ |
| ac | audio codec | ☑ |

`n`, `y`, `t`, `localize.*`, `absolute`, `anime` and the ids come from TMDb when an API key is set;
offline only the file name is used (`t` and translations stay empty, `n` is the parsed title).

## Movies
Done (☑): n, y, ny, type, id, tmdbid, imdbid, primaryTitle, collection, localize.<lang>.n / .y,
plus all media and file bindings.

## Priority 2 – general / episode / movie
Done (☑): e, sxe, ny, absolute, special, regular, anime, type, id, tmdbid, tvdbid, imdbid, anilistid, malid, primaryTitle
Open: d, startdate, es, sn, sy, sc, di, dc, age, alias, pc, subt, az, actors, director, collection,
ci, cy, decade, genre, genres, language, languages, country, runtime, certification, rating, votes,
plex, kodi, emby, jellyfin

## Priority 3 – media info
Done (☑): vc, resolution, width, height, bitdepth, dovi, af, channels, cf, audio, video, text, textLanguages
Open: vcf, hpi, vk, aco, acf, bitrate, vbr, abr, fps, khz, ar, ws, hd, dt, vs, source, edition, tags,
s3d, group, duration, seconds, minutes, hours, media, chapters

## Priority 4 – music
music, medium, album, artist, albumArtist

## Priority 5 – file / misc
Done (☑): original, fn, ext
Open: f, folder, drive, files, relativeFile, mediaFile, mediaFileName, mediaTitle,
bytes, megabytes, gigabytes, ct, crc32, today, home, output, defines, label, info, omdb, order, db

## Functions
Done (☑): pad, lower, upper, trim, space, colon, slash, replace, replaceAll, removeAll, upperInitial, lowerTrail, sortName, initialName, before, after, replaceTrailingBrackets, replacePart, acronym, match, matchAll, validateFileName, round, joining, join, size, first, last, contains, sort, unique, any{}, allOf{}
Open: matchBrackets, roman, clean, ascii, transliterate, replace(map)

Full list:
String: pad, match, matchAll, removeAll, replace, space, colon, slash, validateFileName, lower, upper,
upperInitial, lowerTrail, sortName, initialName, before, after, replaceAll, replaceTrailingBrackets,
replacePart, matchBrackets, acronym, roman, clean, ascii, transliterate
Number: pad, round · List: joining · Control: any{}, allOf{}
