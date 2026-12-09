# mediasort in Docker / on a QNAP NAS

The image runs `mediasort serve --watch`: the web UI on port 8080 plus the watcher, which checks
the download folders and moves finished files into the library. It contains ffprobe (FFmpeg) and works on any Linux x86_64 or arm64 Docker host,
including the QNAP TS-253D (Container Station).

Files: [`Dockerfile`](../Dockerfile), [`docker/docker-compose.yml`](../docker/docker-compose.yml).

## Paths: mount `/share` as one volume

The compose file mounts the NAS's whole `/share` tree at the same path inside the container:

```yaml
volumes:
  - ./config:/config
  - /share:/share
```

Why:

- **Fast moves.** A move between two separate volumes (for example `/downloads` and `/movies`) is
  always a full copy plus delete, even when both are on the same disk. Inside one volume it is an
  instant rename.
- **Same paths as on the NAS.** QNAP shares are symlinks (`/share/Movies` → `/share/CACHEDEV1_DATA/Movies`),
  and they keep working when the paths are the same inside the container.
- **Hard links** (`--action hardlink`) only work inside one volume.

In the formats, use the NAS paths instead of the Windows UNC paths. For example,
`\\NAS\Movies\Serien/…` becomes `/share/Movies/Serien/…`:

```toml
[formats]
series = '''/share/Movies/Serien/{ audio.language =~ /de/ ? localize.de.n : n } ({y})/{'Season '+s00}/{ audio.language =~ /de/ ? localize.de.n : n } ({y}){' CD'+pi}{'.'+lang} {s00e00}-{ audio.language =~ /de/ ? localize.de.t : t }{"_"+audioLanguages.ISO3}{"_"+vf}{"_"+hdr}{"_"+ac}'''
movie = '''/share/Movies/Filme/{ audio.language =~ /de/ ? localize.de.n : n } ({y})/{ audio.language =~ /de/ ? localize.de.n : n } ({y}){' CD'+pi}{'.'+lang}{"_"+vf}{"_"+hdr}{"_"+ac}'''
```

(`'''…'''` is a TOML literal string: backslashes and quotes stay as they are.)

## Option A: build and run on the QNAP

1. **Enable SSH:** Control Panel → Network & File Services → Telnet / SSH.
2. **Copy the project** (the whole `mediasort` folder, `target` not needed) to the NAS, for example
   to `\\NAS\Container\mediasort`. On the NAS that is `/share/Container/mediasort`.
3. **Connect and prepare the config folder.** In the commands below, `1000:100` must match `user:`
   in the compose file. To find the right uid/gid, run `id <your user>` on the NAS.

   ```sh
   ssh admin@NAS
   cd /share/Container/mediasort/docker
   mkdir -p config && chown 1000:100 config
   ```

4. **Build the image and create the settings file.** The first build compiles mediasort and takes
   about 10–20 minutes on the J4125.

   ```sh
   docker compose build
   docker compose run --rm mediasort config init
   ```

5. **Edit `config/config.toml`.** Over SMB it is at `\\NAS\Container\mediasort\docker\config\config.toml`.
   Set `tmdb.api_key` and the formats with `/share/...` paths as shown above. Check with:

   ```sh
   docker compose run --rm mediasort config show
   ```

6. **Try it in test mode first.** This changes nothing:

   ```sh
   docker compose run --rm mediasort rename /share/Download
   ```

7. **Set a password for the web UI.** It is reachable from your network:

   ```sh
   docker compose run --rm mediasort config set web.password <PASSWORD>
   ```

8. **Start it** and open `http://NAS:8080` (any user name, your password):

   Port 8080 taken on the NAS? Create `docker/.env` with `MEDIASORT_PORT=8095` (any free port) and
   open `http://NAS:8095` instead. Updates of the sources keep this file.


   ```sh
   docker compose up -d
   docker compose logs -f
   ```

   On the Watcher tab, click *Add folder…* and pick `/share/Download`; it is watched right away
   (after a restart of the container too). *Options* sets action, timing, *Treat as* and own formats
   for that folder; add more folders the same way. Formats, the TMDb key and all other settings can
   be changed in the UI too.

Without the UI: `command: ["watch", "/share/Download"]` in the compose file (no `ports:` needed).
Plain `watch` refuses to start without a settings file, so it never renames with the built-in defaults.

**Stop:** `docker compose stop`. The watcher finishes the file it is moving and exits. After a
reboot of the NAS it starts again by itself (`restart: unless-stopped`).

**Update:** copy the new sources, then run `docker compose up -d --build`.

## What is in `/config`

- `config.toml`: the settings (also edited in the web UI)
- `history.jsonl`: every move/copy/hard link, for undo in the History tab, or on the command line:

  ```sh
  docker compose run --rm mediasort history --files
  docker compose run --rm mediasort undo        # the latest run; undo <ID> for another one
  ```

Back up the folder together with the container settings.

## Post-processing in the container

Playlists, time stamps, artwork and NFO files work as on Windows. Artwork and NFO need the TMDb key,
and MusicBrainz (music tags) needs internet access from the container.

Own scripts run with `sh` (BusyBox) instead of PowerShell. The image has `wget`, not `curl`. Example:
refresh a Jellyfin library that runs in another container on the same NAS:

```sh
wget -qO- --post-data= "http://NAS:8096/Library/Refresh?api_key=KEY"
```

Scripts get `MEDIASORT_FILES`, `MEDIASORT_FOLDERS`, `MEDIASORT_KIND` and `MEDIASORT_ACTION`
(see the README).

## Option B: build on a PC, import on the QNAP

This needs Docker Desktop on the PC:

```powershell
docker build -t mediasort:latest .
docker save mediasort:latest -o mediasort.tar
```

In Container Station, go to Images → Import and select `mediasort.tar`. Then use the compose file
without the `build:` section (Applications → Create), or run the steps from option A with `image: mediasort:latest`.

## Plain `docker run`

```sh
docker run -d --name mediasort --restart unless-stopped --user 1000:100 -p 8080:8080 \
  -e TZ=Europe/Berlin -v /share/Container/mediasort/config:/config -v /share:/share \
  mediasort:latest
```

## Troubleshooting

| Message | Cause |
|---|---|
| `no settings file at /config/config.toml` | Run `config init` (step 4). |
| `cannot write /config/config.toml: Permission denied` | The `config` folder does not belong to the `user:` from the compose file (step 3). |
| `Permission denied` when moving | That uid/gid has no write access to the share. Grant it in the QNAP share permissions or use another `user:`. |
| `TMDb not reachable` | The container has no internet or DNS. Check the NAS network settings. |
| `MusicBrainz is busy` | MusicBrainz limits requests; try the preview again a minute later. |
| A user script fails with `not found` | The image has BusyBox tools only (`wget`, no `curl` or PowerShell). |
| Times in the log are wrong | Set `TZ` (for example `Europe/Berlin`). |
