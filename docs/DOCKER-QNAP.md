# mediasort in Docker / on a QNAP NAS

The image runs `mediasort watch`: it checks a download folder and moves finished files into the
library. It contains ffprobe (FFmpeg) and works on any Linux x86_64 or arm64 Docker host,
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

7. **Start the watcher.** Without a settings file the watcher refuses to start, so it never renames
   with the built-in defaults.

   ```sh
   docker compose up -d
   docker compose logs -f
   ```

The watched folder is set in `command:` in the compose file (`/share/Download`). To use
`watch.folders` from `config.toml` instead, change it to `command: ["watch"]`.

**Stop:** `docker compose stop`. The watcher finishes the file it is moving and exits. After a
reboot of the NAS it starts again by itself (`restart: unless-stopped`).

**Update:** copy the new sources, then run `docker compose up -d --build`.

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
docker run -d --name mediasort --restart unless-stopped --user 1000:100 \
  -e TZ=Europe/Berlin -v /share/Container/mediasort/config:/config -v /share:/share \
  mediasort:latest watch /share/Download
```

## Troubleshooting

| Message | Cause |
|---|---|
| `no settings file at /config/config.toml` | Run `config init` (step 4). |
| `cannot write /config/config.toml: Permission denied` | The `config` folder does not belong to the `user:` from the compose file (step 3). |
| `Permission denied` when moving | That uid/gid has no write access to the share. Grant it in the QNAP share permissions or use another `user:`. |
| `TMDb not reachable` | The container has no internet or DNS. Check the NAS network settings. |
| Times in the log are wrong | Set `TZ` (for example `Europe/Berlin`). |
