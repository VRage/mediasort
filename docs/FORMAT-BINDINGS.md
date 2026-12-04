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
| n | series / movie name | ☐ |
| y | year | ☐ |
| s, s00 | season (raw / padded) | ☐ |
| s00e00 | S01E02 | ☐ |
| t | episode title | ☐ |
| pi | part index | ☐ |
| lang | subtitle language | ☐ |
| localize.<lang>.n / .t | localized name / title | ☐ |
| audio (stream list, `.language` spreads) | audio streams | ☐ |
| audioLanguages (`.ISO3`) | audio languages | ☐ |
| vf | 1080p / 2160p … | ☐ |
| hdr | HDR10 / Dolby Vision … | ☐ |
| ac | audio codec | ☐ |

## Priority 2 – general / episode / movie
e, sxe, d, startdate, absolute, ny, es, sn, sy, sc, di, dc, age, special, primaryTitle, alias,
id, tmdbid, tvdbid, imdbid, pc, subt, az, type, anime, regular, actors, director, collection, ci, cy,
decade, genre, genres, language, languages, country, runtime, certification, rating, votes,
plex, kodi, emby, jellyfin

## Priority 3 – media info
vcf, vc, cf, hpi, vk, aco, acf, af, channels, resolution, width, height, bitdepth, dovi, bitrate,
vbr, abr, fps, khz, ar, ws, hd, dt, vs, source, edition, tags, s3d, group, textLanguages,
duration, seconds, minutes, hours, media, video, text, chapters

## Priority 4 – music
music, medium, album, artist, albumArtist

## Priority 5 – file / misc
original, fn, ext, f, folder, drive, files, relativeFile, mediaFile, mediaFileName, mediaTitle,
bytes, megabytes, gigabytes, ct, crc32, today, home, output, defines, label, info, omdb, order, db

## Functions
String: pad, match, matchAll, removeAll, replace, space, colon, slash, validateFileName, lower, upper,
upperInitial, lowerTrail, sortName, initialName, before, after, replaceAll, replaceTrailingBrackets,
replacePart, matchBrackets, acronym, roman, clean, ascii, transliterate
Number: pad, round · List: joining · Control: any{}, allOf{}
