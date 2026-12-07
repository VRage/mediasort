//! [`ArchiveReader`] for RAR (built-in unrar library, also split into volumes), ZIP and 7z.
//! Encrypted archives are not supported.

use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::path::Path;

use mediasort_application::ports::{ArchiveEntry, ArchiveReader, PortError, ProgressFn};

pub struct LocalArchiveReader;

/// Kind of archive by its name: `rar`, `zip`, `7z`, `tar`, `tar.gz`, `tar.bz2`, `tar.xz`,
/// `tar.zst`; else the extension.
fn kind(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let short = [("tgz", "tar.gz"), ("tbz2", "tar.bz2"), ("txz", "tar.xz")];
    for (ext, kind) in short {
        if name.ends_with(&format!(".{ext}")) {
            return kind.into();
        }
    }
    for kind in ["tar.gz", "tar.bz2", "tar.xz", "tar.zst"] {
        if name.ends_with(&format!(".{kind}")) {
            return kind.into();
        }
    }
    path.extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

fn error(archive: &Path, message: impl std::fmt::Display) -> PortError {
    let name = archive.file_name().unwrap_or_default().to_string_lossy();
    PortError(format!("{name}: {message}"))
}

/// Writes unpacked data into the target file, up to an optional limit, and reports progress.
struct Sink<'a> {
    file: io::BufWriter<File>,
    written: u64,
    limit: Option<u64>,
    total: u64,
    progress: ProgressFn<'a>,
}

impl<'a> Sink<'a> {
    fn create(
        target: &Path,
        limit: Option<u64>,
        total: u64,
        progress: ProgressFn<'a>,
    ) -> io::Result<Self> {
        Ok(Self {
            file: io::BufWriter::with_capacity(1 << 20, File::create(target)?),
            written: 0,
            limit,
            total,
            progress,
        })
    }

    /// True once the limit is reached: the rest is not needed.
    fn full(&self) -> bool {
        self.limit.is_some_and(|l| self.written >= l)
    }

    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        let take = match self.limit {
            Some(limit) => data.len().min(limit.saturating_sub(self.written) as usize),
            None => data.len(),
        };
        self.file.write_all(&data[..take])?;
        let before = self.written >> 22;
        self.written += take as u64;
        // Every 4 MiB, not for each small chunk.
        if self.written >> 22 != before {
            (self.progress)(self.written, self.total);
        }
        Ok(())
    }

    fn copy(&mut self, reader: &mut dyn Read) -> io::Result<()> {
        let mut buffer = vec![0; 1 << 20];
        while !self.full() {
            let n = reader.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            self.write(&buffer[..n])?;
        }
        Ok(())
    }

    fn finish(mut self) -> io::Result<()> {
        self.file.flush()?;
        (self.progress)(self.written, self.total);
        Ok(())
    }
}

impl ArchiveReader for LocalArchiveReader {
    fn entries(&self, archive: &Path) -> Result<Vec<ArchiveEntry>, PortError> {
        let entries = match kind(archive).as_str() {
            "rar" => rar::entries(archive),
            "zip" => zip_entries(archive),
            "7z" => sevenz_entries(archive),
            tar if tar.starts_with("tar") => tar_entries(archive),
            other => Err(format!("unsupported archive type .{other}")),
        };
        entries.map_err(|e| error(archive, e))
    }

    fn extract(
        &self,
        archive: &Path,
        entry: &str,
        target: &Path,
        limit: Option<u64>,
        progress: ProgressFn<'_>,
    ) -> Result<(), PortError> {
        let done = match kind(archive).as_str() {
            "rar" => rar::extract(archive, entry, target, limit, progress),
            "zip" => zip_extract(archive, entry, target, limit, progress),
            "7z" => sevenz_extract(archive, entry, target, limit, progress),
            tar if tar.starts_with("tar") => tar_extract(archive, entry, target, limit, progress),
            other => Err(format!("unsupported archive type .{other}")),
        };
        done.map_err(|e| error(archive, format!("{entry}: {e}")))
    }
}

fn zip_open(archive: &Path) -> Result<zip::ZipArchive<BufReader<File>>, String> {
    let file = File::open(archive).map_err(|e| e.to_string())?;
    zip::ZipArchive::new(BufReader::new(file)).map_err(|e| e.to_string())
}

fn zip_entries(archive: &Path) -> Result<Vec<ArchiveEntry>, String> {
    let mut zip = zip_open(archive)?;
    let mut entries = Vec::new();
    for index in 0..zip.len() {
        let file = zip.by_index_raw(index).map_err(|e| e.to_string())?;
        if !file.is_dir() {
            entries.push(ArchiveEntry {
                name: file.name().replace('\\', "/"),
                size: file.size(),
            });
        }
    }
    Ok(entries)
}

fn zip_extract(
    archive: &Path,
    entry: &str,
    target: &Path,
    limit: Option<u64>,
    progress: ProgressFn<'_>,
) -> Result<(), String> {
    let mut zip = zip_open(archive)?;
    let index = (0..zip.len())
        .find(|&i| {
            zip.name_for_index(i)
                .is_some_and(|n| n.replace('\\', "/") == entry)
        })
        .ok_or("not in the archive")?;
    let mut file = zip.by_index(index).map_err(|e| e.to_string())?;
    let mut sink = Sink::create(target, limit, file.size(), progress).map_err(|e| e.to_string())?;
    sink.copy(&mut file).map_err(|e| e.to_string())?;
    sink.finish().map_err(|e| e.to_string())
}

fn sevenz_open(archive: &Path) -> Result<(File, sevenz_rust2::Archive), String> {
    let mut file = File::open(archive).map_err(|e| e.to_string())?;
    let read = sevenz_rust2::Archive::read(&mut file, &sevenz_rust2::Password::empty())
        .map_err(|e| e.to_string())?;
    Ok((file, read))
}

fn sevenz_entries(archive: &Path) -> Result<Vec<ArchiveEntry>, String> {
    let (_, read) = sevenz_open(archive)?;
    Ok(read
        .files
        .iter()
        .filter(|f| !f.is_directory())
        .map(|f| ArchiveEntry {
            name: f.name().replace('\\', "/"),
            size: f.size,
        })
        .collect())
}

fn sevenz_extract(
    archive: &Path,
    entry: &str,
    target: &Path,
    limit: Option<u64>,
    progress: ProgressFn<'_>,
) -> Result<(), String> {
    let (mut file, read) = sevenz_open(archive)?;
    let index = read
        .files
        .iter()
        .position(|f| !f.is_directory() && f.name().replace('\\', "/") == entry)
        .ok_or("not in the archive")?;
    let total = read.files[index].size;
    let mut sink = Sink::create(target, limit, total, progress).map_err(|e| e.to_string())?;
    // Empty files have no data block.
    if let Some(block) = read.stream_map.file_block_index[index] {
        let password = sevenz_rust2::Password::empty();
        let mut failure = None;
        sevenz_rust2::BlockDecoder::new(1, block, &read, &password, &mut file)
            .for_each_entries(&mut |found, data| {
                if found.name() != read.files[index].name() {
                    // Files before it in the same block must be read through.
                    io::copy(data, &mut io::sink())?;
                    return Ok(true);
                }
                if let Err(e) = sink.copy(data) {
                    failure = Some(e.to_string());
                }
                Ok(false)
            })
            .map_err(|e| e.to_string())?;
        if let Some(e) = failure {
            return Err(e);
        }
    }
    sink.finish().map_err(|e| e.to_string())
}

/// The (decompressed) data of a tar archive. A tar has no index: listing reads it through, so
/// compressed ones are unpacked once in full for the list.
fn tar_open(archive: &Path) -> Result<tar::Archive<Box<dyn Read>>, String> {
    let file = BufReader::with_capacity(1 << 20, File::open(archive).map_err(|e| e.to_string())?);
    let data: Box<dyn Read> = match kind(archive).as_str() {
        "tar.gz" => Box::new(flate2::read::MultiGzDecoder::new(file)),
        "tar.bz2" => Box::new(bzip2::read::MultiBzDecoder::new(file)),
        "tar.xz" => Box::new(lzma_rust2::XzReader::new(file, true)),
        "tar.zst" => Box::new(zstd::Decoder::with_buffer(file).map_err(|e| e.to_string())?),
        _ => Box::new(file),
    };
    Ok(tar::Archive::new(data))
}

/// Path of a tar entry with `/`, `None` for anything that is no plain file.
fn tar_name(entry: &tar::Entry<'_, Box<dyn Read>>) -> Option<String> {
    let kind = entry.header().entry_type();
    if !(kind.is_file() || kind.is_contiguous()) {
        return None;
    }
    let path = entry.path().ok()?;
    let name = path.to_string_lossy().replace('\\', "/");
    Some(name.trim_start_matches("./").to_string())
}

fn tar_entries(archive: &Path) -> Result<Vec<ArchiveEntry>, String> {
    let mut tar = tar_open(archive)?;
    let mut entries = Vec::new();
    for entry in tar.entries().map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        if let Some(name) = tar_name(&entry) {
            entries.push(ArchiveEntry {
                name,
                size: entry.size(),
            });
        }
    }
    Ok(entries)
}

fn tar_extract(
    archive: &Path,
    entry: &str,
    target: &Path,
    limit: Option<u64>,
    progress: ProgressFn<'_>,
) -> Result<(), String> {
    let mut tar = tar_open(archive)?;
    for found in tar.entries().map_err(|e| e.to_string())? {
        let mut found = found.map_err(|e| e.to_string())?;
        if tar_name(&found).as_deref() != Some(entry) {
            continue;
        }
        let mut sink =
            Sink::create(target, limit, found.size(), progress).map_err(|e| e.to_string())?;
        sink.copy(&mut found).map_err(|e| e.to_string())?;
        return sink.finish().map_err(|e| e.to_string());
    }
    Err("not in the archive".into())
}

/// RAR through the unrar library (C API): listing, and unpacking into our own sink, which lets
/// us stop after the first bytes and report progress.
mod rar {
    use std::ffi::c_int;
    use std::path::Path;

    use mediasort_application::ports::{ArchiveEntry, ProgressFn};
    use unrar_sys as ffi;

    use super::Sink;

    // unrar uses the registry, security and crypto functions of Windows.
    #[cfg(windows)]
    #[link(name = "advapi32")]
    unsafe extern "system" {}

    struct Handle(*const ffi::Handle);

    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe { ffi::RARCloseArchive(self.0) };
        }
    }

    /// What the callback works with while a file is unpacked.
    struct State<'a> {
        sink: Option<Sink<'a>>,
        error: Option<String>,
        missing_volume: bool,
    }

    fn message(code: c_int) -> String {
        match code {
            ffi::ERAR_NO_MEMORY => "not enough memory".into(),
            ffi::ERAR_BAD_DATA => "the data is damaged (CRC error)".into(),
            ffi::ERAR_BAD_ARCHIVE | ffi::ERAR_UNKNOWN_FORMAT => "not a valid RAR archive".into(),
            ffi::ERAR_EOPEN => "cannot open the archive or one of its volumes".into(),
            ffi::ERAR_ECREATE | ffi::ERAR_EWRITE => "cannot write the unpacked file".into(),
            ffi::ERAR_EREAD => "cannot read the archive".into(),
            ffi::ERAR_MISSING_PASSWORD | ffi::ERAR_BAD_PASSWORD => {
                "encrypted archives are not supported".into()
            }
            other => format!("unrar error {other}"),
        }
    }

    extern "C" fn callback(
        msg: ffi::UINT,
        user: ffi::LPARAM,
        p1: ffi::LPARAM,
        p2: ffi::LPARAM,
    ) -> c_int {
        if user == 0 {
            return 0;
        }
        let state = unsafe { &mut *(user as *mut State<'_>) };
        match msg {
            ffi::UCM_CHANGEVOLUME | ffi::UCM_CHANGEVOLUMEW => {
                if p2 == ffi::RAR_VOL_ASK {
                    // The next volume is not there (yet): stop instead of asking.
                    state.missing_volume = true;
                    -1
                } else {
                    0
                }
            }
            ffi::UCM_PROCESSDATA => {
                let Some(sink) = state.sink.as_mut() else {
                    return 0;
                };
                let data = unsafe { std::slice::from_raw_parts(p1 as *const u8, p2 as usize) };
                if let Err(e) = sink.write(data) {
                    state.error = Some(e.to_string());
                    return -1;
                }
                if sink.full() { -1 } else { 0 }
            }
            // Passwords are not supported.
            ffi::UCM_NEEDPASSWORD | ffi::UCM_NEEDPASSWORDW => -1,
            _ => 0,
        }
    }

    fn open(archive: &Path, mode: ffi::UINT, state: &mut State<'_>) -> Result<Handle, String> {
        let mut data: ffi::OpenArchiveDataEx = unsafe { std::mem::zeroed() };
        #[cfg(windows)]
        let name: Vec<u16> = {
            use std::os::windows::ffi::OsStrExt;
            archive.as_os_str().encode_wide().chain([0]).collect()
        };
        #[cfg(windows)]
        {
            data.archive_name_w = name.as_ptr() as *const _;
        }
        #[cfg(not(windows))]
        let name = std::ffi::CString::new(archive.as_os_str().as_encoded_bytes())
            .map_err(|_| "invalid file name".to_string())?;
        #[cfg(not(windows))]
        {
            data.archive_name = name.as_ptr();
        }
        data.open_mode = mode;
        data.callback = Some(callback);
        data.user_data = state as *mut State<'_> as ffi::LPARAM;
        let handle = unsafe { ffi::RAROpenArchiveEx(&mut data as *mut _) };
        if handle.is_null() || data.open_result != 0 {
            if !handle.is_null() {
                drop(Handle(handle));
            }
            return Err(message(data.open_result as c_int));
        }
        Ok(Handle(handle))
    }

    /// Name (with `/`) and size of the next file; `None` at the end.
    fn next(handle: &Handle) -> Result<Option<(String, u64, bool)>, c_int> {
        let mut header = Box::<ffi::HeaderDataEx>::default();
        let code = unsafe { ffi::RARReadHeaderEx(handle.0, &mut *header as *mut _) };
        match code {
            ffi::ERAR_SUCCESS => {}
            ffi::ERAR_END_ARCHIVE => return Ok(None),
            other => return Err(other),
        }
        let wide = header.filename_w.iter().take_while(|&&c| c != 0);
        #[cfg(windows)]
        let name = String::from_utf16_lossy(&wide.copied().collect::<Vec<u16>>());
        #[cfg(not(windows))]
        let name: String = wide
            .map(|&c| char::from_u32(c as u32).unwrap_or('\u{fffd}'))
            .collect();
        let size = (u64::from(header.unp_size_high) << 32) | u64::from(header.unp_size);
        let dir = header.flags & ffi::RHDF_DIRECTORY != 0;
        Ok(Some((name.replace('\\', "/"), size, dir)))
    }

    fn process(handle: &Handle, operation: c_int) -> c_int {
        unsafe { ffi::RARProcessFileW(handle.0, operation, std::ptr::null(), std::ptr::null()) }
    }

    fn failure(code: c_int, state: &State<'_>) -> String {
        if state.missing_volume {
            "a volume of the archive is missing".into()
        } else if let Some(e) = &state.error {
            e.clone()
        } else {
            message(code)
        }
    }

    pub fn entries(archive: &Path) -> Result<Vec<ArchiveEntry>, String> {
        let mut state = State {
            sink: None,
            error: None,
            missing_volume: false,
        };
        let handle = open(archive, ffi::RAR_OM_LIST, &mut state)?;
        let mut entries: Vec<ArchiveEntry> = Vec::new();
        loop {
            match next(&handle) {
                Ok(None) => break,
                Ok(Some((name, size, dir))) => {
                    if !dir && !entries.iter().any(|e| e.name == name) {
                        entries.push(ArchiveEntry { name, size });
                    }
                    let code = process(&handle, ffi::RAR_SKIP);
                    if code != ffi::ERAR_SUCCESS {
                        return Err(failure(code, &state));
                    }
                }
                Err(code) => return Err(failure(code, &state)),
            }
        }
        Ok(entries)
    }

    pub fn extract(
        archive: &Path,
        entry: &str,
        target: &Path,
        limit: Option<u64>,
        progress: ProgressFn<'_>,
    ) -> Result<(), String> {
        let mut state = State {
            sink: None,
            error: None,
            missing_volume: false,
        };
        let handle = open(archive, ffi::RAR_OM_EXTRACT, &mut state)?;
        loop {
            let (name, size, _) = match next(&handle) {
                Ok(Some(found)) => found,
                Ok(None) => return Err("not in the archive".into()),
                Err(code) => return Err(failure(code, &state)),
            };
            if name != entry {
                let code = process(&handle, ffi::RAR_SKIP);
                if code != ffi::ERAR_SUCCESS {
                    return Err(failure(code, &state));
                }
                continue;
            }
            state.sink =
                Some(Sink::create(target, limit, size, progress).map_err(|e| e.to_string())?);
            // "Test" decompresses and checks the CRC; the data goes to our callback.
            let code = process(&handle, ffi::RAR_TEST);
            let full = state.sink.as_ref().is_some_and(Sink::full);
            if code != ffi::ERAR_SUCCESS && !(full && state.error.is_none()) {
                return Err(failure(code, &state));
            }
            let sink = state.sink.take().expect("sink set above");
            return sink.finish().map_err(|e| e.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zip_with(path: &Path, files: &[(&str, &[u8])]) {
        let mut zip = zip::ZipWriter::new(File::create(path).unwrap());
        for (name, data) in files {
            zip.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn lists_and_unpacks_zip_files_in_full_or_only_their_start() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("Show.zip");
        let video = vec![7u8; 3 << 20];
        zip_with(
            &archive,
            &[("Show/Show.S01E01.mkv", &video), ("Show/info.nfo", b"nfo")],
        );
        let reader = LocalArchiveReader;
        let entries = reader.entries(&archive).unwrap();
        assert_eq!(
            entries,
            vec![
                ArchiveEntry {
                    name: "Show/Show.S01E01.mkv".into(),
                    size: 3 << 20
                },
                ArchiveEntry {
                    name: "Show/info.nfo".into(),
                    size: 3
                }
            ]
        );

        let target = dir.path().join("out.mkv");
        let mut last = (0, 0);
        reader
            .extract(
                &archive,
                "Show/Show.S01E01.mkv",
                &target,
                None,
                &mut |d, t| last = (d, t),
            )
            .unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), video);
        assert_eq!(last, (3 << 20, 3 << 20));

        let head = dir.path().join("head.mkv");
        reader
            .extract(
                &archive,
                "Show/Show.S01E01.mkv",
                &head,
                Some(1000),
                &mut |_, _| {},
            )
            .unwrap();
        assert_eq!(std::fs::metadata(&head).unwrap().len(), 1000);

        let err = reader
            .extract(&archive, "nope.mkv", &head, None, &mut |_, _| {})
            .unwrap_err();
        assert_eq!(err.0, "Show.zip: nope.mkv: not in the archive");
        let err = reader.entries(&dir.path().join("out.mkv")).unwrap_err();
        assert!(err.0.starts_with("out.mkv: unsupported"), "{}", err.0);
    }

    /// A tar with a video, a subtitle in a folder and a link, written with `compress`.
    fn tar_with(path: &Path, compress: impl FnOnce(File) -> Box<dyn Write>) {
        let mut tar = tar::Builder::new(compress(File::create(path).unwrap()));
        let mut add = |name: &str, data: &[u8]| {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, name, data).unwrap();
        };
        add("./Movie.2020/Movie.2020.mkv", &vec![5u8; 300_000]);
        add("Movie.2020/Subs/Movie.2020.de.srt", b"sub");
        let mut link = tar::Header::new_gnu();
        link.set_entry_type(tar::EntryType::Symlink);
        link.set_size(0);
        link.set_cksum();
        tar.append_link(&mut link, "Movie.2020/link.mkv", "Movie.2020.mkv")
            .unwrap();
        tar.into_inner().unwrap().flush().unwrap();
    }

    #[test]
    fn lists_and_unpacks_tar_files_plain_and_compressed() {
        let dir = tempfile::tempdir().unwrap();
        type Compress = fn(File) -> Box<dyn Write>;
        let kinds: [(&str, Compress); 6] = [
            ("x.tar", |f| Box::new(f)),
            ("x.tar.gz", |f| {
                Box::new(flate2::write::GzEncoder::new(
                    f,
                    flate2::Compression::fast(),
                ))
            }),
            ("x.tgz", |f| {
                Box::new(flate2::write::GzEncoder::new(
                    f,
                    flate2::Compression::fast(),
                ))
            }),
            ("x.tar.bz2", |f| {
                Box::new(bzip2::write::BzEncoder::new(f, bzip2::Compression::fast()))
            }),
            ("x.tar.xz", |f| {
                Box::new(lzma_rust2::XzWriter::new(f, lzma_rust2::XzOptions::default()).unwrap())
            }),
            ("x.tar.zst", |f| {
                Box::new(zstd::Encoder::new(f, 1).unwrap().auto_finish())
            }),
        ];
        for (name, compress) in kinds {
            let archive = dir.path().join(name);
            tar_with(&archive, compress);
            let entries = LocalArchiveReader.entries(&archive).unwrap();
            assert_eq!(
                entries,
                vec![
                    ArchiveEntry {
                        name: "Movie.2020/Movie.2020.mkv".into(),
                        size: 300_000
                    },
                    ArchiveEntry {
                        name: "Movie.2020/Subs/Movie.2020.de.srt".into(),
                        size: 3
                    }
                ],
                "{name}: no link, no ./"
            );
            let target = dir.path().join(format!("{name}.srt"));
            LocalArchiveReader
                .extract(
                    &archive,
                    "Movie.2020/Subs/Movie.2020.de.srt",
                    &target,
                    None,
                    &mut |_, _| {},
                )
                .unwrap();
            assert_eq!(std::fs::read(&target).unwrap(), b"sub", "{name}");
            let head = dir.path().join(format!("{name}.mkv"));
            LocalArchiveReader
                .extract(
                    &archive,
                    "Movie.2020/Movie.2020.mkv",
                    &head,
                    Some(1000),
                    &mut |_, _| {},
                )
                .unwrap();
            assert_eq!(std::fs::read(&head).unwrap(), vec![5u8; 1000], "{name}");
        }
    }

    #[test]
    fn broken_archives_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a.rar", "a.zip", "a.7z", "a.tar.gz", "a.tar.xz"] {
            let path = dir.path().join(name);
            std::fs::write(&path, b"not an archive at all").unwrap();
            assert!(LocalArchiveReader.entries(&path).is_err(), "{name}");
        }
        assert!(
            LocalArchiveReader
                .entries(&dir.path().join("missing.rar"))
                .is_err()
        );
    }

    #[test]
    fn lists_and_unpacks_7z_files() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        std::fs::create_dir_all(src.join("Sub")).unwrap();
        std::fs::write(src.join("a.srt"), b"subtitle").unwrap();
        std::fs::write(src.join("Sub").join("b.mkv"), vec![1u8; 5000]).unwrap();
        let archive = dir.path().join("x.7z");
        sevenz_rust2::compress_to_path(&src, &archive).unwrap();

        let reader = LocalArchiveReader;
        let mut names: Vec<String> = reader
            .entries(&archive)
            .unwrap()
            .into_iter()
            .map(|e| format!("{} {}", e.name, e.size))
            .collect();
        names.sort();
        assert_eq!(names, ["Sub/b.mkv 5000", "a.srt 8"]);
        let target = dir.path().join("b.mkv");
        reader
            .extract(&archive, "Sub/b.mkv", &target, None, &mut |_, _| {})
            .unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), vec![1u8; 5000]);
        reader
            .extract(&archive, "a.srt", &target, None, &mut |_, _| {})
            .unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"subtitle");
    }
}

#[cfg(test)]
mod rar_tests {
    use super::*;
    use std::path::PathBuf;

    fn data(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/data")
            .join(name)
    }

    #[test]
    fn lists_and_unpacks_rar_files() {
        let reader = LocalArchiveReader;
        let archive = data("version.rar");
        assert_eq!(
            reader.entries(&archive).unwrap(),
            vec![ArchiveEntry {
                name: "VERSION".into(),
                size: 11
            }]
        );
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("VERSION");
        let mut last = (0, 0);
        reader
            .extract(&archive, "VERSION", &target, None, &mut |d, t| {
                last = (d, t)
            })
            .unwrap();
        let text = std::fs::read(&target).unwrap();
        assert_eq!(text.len(), 11);
        assert_eq!(last, (11, 11));

        let head = dir.path().join("head");
        reader
            .extract(&archive, "VERSION", &head, Some(4), &mut |_, _| {})
            .unwrap();
        assert_eq!(std::fs::read(&head).unwrap(), text[..4]);

        let solid = dir.path().join("solid");
        reader
            .extract(
                &data("solid.rar"),
                ".gitignore",
                &solid,
                None,
                &mut |_, _| {},
            )
            .unwrap();
        assert_eq!(std::fs::metadata(&solid).unwrap().len(), 18);

        let missing = reader
            .extract(&archive, "nope", &head, None, &mut |_, _| {})
            .unwrap_err();
        assert_eq!(missing.0, "version.rar: nope: not in the archive");
    }

    #[test]
    fn encrypted_rar_files_and_missing_volumes_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        let err = LocalArchiveReader
            .extract(
                &data("crypted.rar"),
                ".gitignore",
                &dir.path().join("x"),
                None,
                &mut |_, _| {},
            )
            .unwrap_err();
        assert!(err.0.contains("encrypted"), "{}", err.0);
        let err = LocalArchiveReader
            .entries(&data("archive.part1.rar"))
            .unwrap_err();
        assert_eq!(
            err.0,
            "archive.part1.rar: a volume of the archive is missing"
        );
    }
}
