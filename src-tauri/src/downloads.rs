use std::fs::File;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};
use tokio::io::AsyncWriteExt;
use tokio::sync::Semaphore;

use crate::api::{self, Upload};
use crate::filter::Filter;
use crate::state::{self, AppState, ManifestEntry, Settings, err};

const ATTEMPTS: u32 = 3;
pub const LOOKUPS: usize = 8;

#[derive(Deserialize, Clone)]
pub struct QueueItem {
    pub game_id: u64,
    pub key_id: u64,
    pub creator: String,
    pub title: String,
    pub classification: String,
}

#[derive(Serialize, Clone)]
struct Progress<'a> {
    game_id: u64,
    upload_id: u64,
    filename: &'a str,
    received: u64,
    total: u64,
    state: &'a str,
    error: Option<String>,
}

fn emit(app: &AppHandle, game_id: u64, u: Option<&Upload>, received: u64, total: u64, state: &str, error: Option<String>) {
    let p = Progress {
        game_id,
        upload_id: u.map_or(0, |u| u.id),
        filename: u.map_or("", |u| u.filename.as_str()),
        received,
        total,
        state,
        error,
    };
    let _ = app.emit("download-progress", p);
}

// Valid on every OS: no Windows-illegal characters, reserved device names, or trailing dots/spaces.
pub fn sanitize(s: &str) -> String {
    let out: String = s.chars().map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c }).collect();
    let out = out.trim().trim_end_matches(['.', ' ']).to_string();
    if out.is_empty() {
        return "_".into();
    }
    let stem = out.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit());
    if reserved { format!("_{out}") } else { out }
}

// Verbatim paths lift the 260 character MAX_PATH limit on Windows.
pub fn long_path(p: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let s = p.to_string_lossy();
        if p.is_absolute() && !s.starts_with(r"\\?\") {
            return match s.strip_prefix(r"\\") {
                Some(unc) => PathBuf::from(format!(r"\\?\UNC\{unc}")),
                None => PathBuf::from(format!(r"\\?\{s}")),
            };
        }
    }
    p.to_path_buf()
}

// Archive entry name to a path under dest, or None when it would escape dest.
fn safe_join(dest: &Path, name: &str) -> Option<PathBuf> {
    let mut out = dest.to_path_buf();
    let normalized = name.replace('\\', "/");
    for c in Path::new(&normalized).components() {
        match c {
            Component::Normal(part) => out.push(sanitize(&part.to_string_lossy())),
            Component::CurDir => {}
            _ => return None,
        }
    }
    (out != dest).then_some(out)
}

fn write_entry(path: &Path, reader: &mut dyn Read) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(err)?;
    }
    let mut f = File::create(path).map_err(err)?;
    std::io::copy(reader, &mut f).map_err(err)?;
    f.flush().map_err(err)?;
    mark_program(path)
}

// Archives made on Windows carry no permissions, so programs are recognized by their first bytes.
fn mark_program(_path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut head = Vec::new();
        File::open(_path).and_then(|f| f.take(4).read_to_end(&mut head)).map_err(err)?;
        let mach_o = matches!(head[..], [0xcf | 0xce, 0xfa, 0xed, 0xfe] | [0xca, 0xfe, 0xba, 0xbe]);
        if mach_o || head.starts_with(b"\x7fELF") || head.starts_with(b"#!") {
            std::fs::set_permissions(_path, std::fs::Permissions::from_mode(0o755)).map_err(err)?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Zip,
    TarGz,
    SevenZ,
    Rar,
}

pub fn archive_kind(name: &str) -> Option<(Kind, &str)> {
    let lower = name.to_ascii_lowercase();
    [(".tar.gz", Kind::TarGz), (".tgz", Kind::TarGz), (".zip", Kind::Zip), (".7z", Kind::SevenZ), (".rar", Kind::Rar)]
        .into_iter()
        .find(|(ext, _)| lower.ends_with(ext))
        .map(|(ext, k)| (k, &name[..name.len() - ext.len()]))
}

fn extract(kind: Kind, archive: &Path, dest: &Path, filter: &Filter) -> Result<(), String> {
    // Files create their own folders, so when filtering, folder entries would only leave empty ones behind.
    let target = |name: &str, is_dir: bool| {
        let skip = if is_dir { !filter.is_empty() } else { filter.skips_entry(name) };
        if skip { None } else { safe_join(dest, name) }
    };
    std::fs::create_dir_all(dest).map_err(err)?;
    match kind {
        Kind::Zip => {
            let mut zip = zip::ZipArchive::new(File::open(archive).map_err(err)?).map_err(err)?;
            for i in 0..zip.len() {
                let mut entry = zip.by_index(i).map_err(err)?;
                let Some(path) = target(entry.name(), entry.is_dir()) else { continue };
                if entry.is_dir() {
                    std::fs::create_dir_all(&path).map_err(err)?;
                } else if entry.is_file() {
                    write_entry(&path, &mut entry)?;
                }
            }
            Ok(())
        }
        Kind::TarGz => {
            let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(File::open(archive).map_err(err)?));
            for entry in tar.entries().map_err(err)? {
                let mut entry = entry.map_err(err)?;
                let name = entry.path().map_err(err)?.to_string_lossy().into_owned();
                let kind = entry.header().entry_type();
                let Some(path) = target(&name, kind.is_dir()) else { continue };
                match kind {
                    tar::EntryType::Directory => std::fs::create_dir_all(&path).map_err(err)?,
                    tar::EntryType::Regular => write_entry(&path, &mut entry)?,
                    _ => {}
                }
            }
            Ok(())
        }
        Kind::SevenZ => sevenz_rust2::decompress_file_with_extract_fn(archive, dest, |entry, reader, _| {
            if let Some(path) = target(entry.name(), entry.is_directory()) {
                if entry.is_directory() {
                    std::fs::create_dir_all(&path)?;
                } else {
                    write_entry(&path, reader).map_err(std::io::Error::other)?;
                }
            }
            Ok(true)
        })
        .map_err(err),
        Kind::Rar => {
            let mut rar = unrar::Archive::new(archive).open_for_processing().map_err(err)?;
            while let Some(header) = rar.read_header().map_err(err)? {
                let entry = header.entry();
                rar = match target(&entry.filename.to_string_lossy(), entry.is_directory()) {
                    Some(path) if entry.is_file() => {
                        if let Some(parent) = path.parent() {
                            std::fs::create_dir_all(parent).map_err(err)?;
                        }
                        let next = header.extract_to(&path).map_err(err)?;
                        mark_program(&path)?;
                        next
                    }
                    Some(path) => {
                        std::fs::create_dir_all(&path).map_err(err)?;
                        header.skip().map_err(err)?
                    }
                    None => header.skip().map_err(err)?,
                };
            }
            Ok(())
        }
    }
}

pub fn enqueue(app: AppHandle, items: Vec<QueueItem>) {
    let st = app.state::<AppState>();
    let settings = st.settings();
    let Some(token) = settings.token.clone() else { return };
    let sem = st.semaphore(settings.parallel);
    let mut lookups = Vec::new();
    for item in items {
        if let Some(cancel) = st.start_job((item.game_id, 0)) {
            emit(&app, item.game_id, None, 0, 0, "queued", None);
            lookups.push((item, cancel));
        }
    }

    tauri::async_runtime::spawn(async move {
        let (app, settings, token, sem) = (&app, &settings, &token, &sem);
        futures_util::stream::iter(lookups)
            .for_each_concurrent(LOOKUPS, |(item, cancel)| async move {
                let (state, note) = tokio::select! {
                    _ = cancel.notified() => ("cancelled", None),
                    r = queue_uploads(app, settings, token, sem, &item) => r.unwrap_or_else(|e| ("error", Some(e))),
                };
                app.state::<AppState>().end_job((item.game_id, 0));
                emit(app, item.game_id, None, 0, 0, state, note);
            })
            .await;
    });
}

// Starts a download for each missing upload and returns the outcome of the lookup itself.
async fn queue_uploads(
    app: &AppHandle,
    settings: &Settings,
    token: &str,
    sem: &Arc<Semaphore>,
    item: &QueueItem,
) -> Result<(&'static str, Option<String>), String> {
    let st = app.state::<AppState>();
    let mut uploads = api::uploads(&st.client, token, item.game_id, item.key_id).await?;
    uploads.retain(Upload::downloadable);
    if uploads.is_empty() {
        return Ok(("skipped", Some("This item has no downloadable files".into())));
    }
    uploads.retain(|u| settings.wants(u, &item.classification));
    if uploads.is_empty() {
        return Ok(("skipped", Some("Your settings skip every file. Use Files to pick some anyway.".into())));
    }
    let manifest = state::load_present(&settings.download_dir);
    uploads.retain(|u| !state::is_current(u, &manifest));
    if uploads.is_empty() {
        return Ok(("done", None));
    }
    for u in uploads {
        let job = (item.game_id, u.id);
        let Some(cancel) = st.start_job(job) else { continue };
        emit(app, item.game_id, Some(&u), 0, u.size.unwrap_or(0), "queued", None);
        let (app, settings, token, sem, item) = (app.clone(), settings.clone(), token.to_string(), sem.clone(), item.clone());
        tauri::async_runtime::spawn(async move {
            // Only the transfer can be cancelled, unpacking always runs to the end.
            let fetched = tokio::select! {
                _ = cancel.notified() => None,
                r = async {
                    let permit = sem.acquire_owned().await;
                    (fetch_with_retry(&app, &settings, &token, &item, &u).await, permit)
                } => Some(r),
            };
            let (received, state, note) = match fetched {
                None => (0, "cancelled", None),
                Some((Err(e), _)) => (0, "error", Some(e)),
                Some((Ok(received), _permit)) => match store(&app, &settings, &item, &u, received).await {
                    Ok(note) => (received, "done", note),
                    Err(e) => (0, "error", Some(e)),
                },
            };
            app.state::<AppState>().end_job(job);
            emit(&app, item.game_id, Some(&u), received, received, state, note);
        });
    }
    Ok(("found", None))
}

async fn fetch_with_retry(app: &AppHandle, settings: &Settings, token: &str, item: &QueueItem, u: &Upload) -> Result<u64, String> {
    let mut attempt = 1;
    loop {
        match fetch(app, settings, token, item, u).await {
            Err(e) if attempt < ATTEMPTS => emit(app, item.game_id, Some(u), 0, 0, "queued", Some(format!("retrying: {e}"))),
            result => return result,
        }
        tokio::time::sleep(Duration::from_secs(2u64.pow(attempt))).await;
        attempt += 1;
    }
}

fn game_dir(settings: &Settings, item: &QueueItem) -> PathBuf {
    let base = if settings.by_creator { settings.download_dir.join(sanitize(&item.creator)) } else { settings.download_dir.clone() };
    base.join(sanitize(&item.title))
}

fn version_tag(u: &Upload) -> String {
    match (&u.md5_hash, &u.updated_at) {
        (Some(h), _) if h.len() >= 8 => h[..8].to_string(),
        (_, Some(t)) => t.chars().filter(char::is_ascii_alphanumeric).collect(),
        _ => u.id.to_string(),
    }
}

// Downloads and verifies one upload, returning its size.
async fn fetch(app: &AppHandle, settings: &Settings, token: &str, item: &QueueItem, u: &Upload) -> Result<u64, String> {
    let fs_dir = long_path(&game_dir(settings, item));
    tokio::fs::create_dir_all(&fs_dir).await.map_err(err)?;
    let filename = sanitize(&u.filename);
    let file = fs_dir.join(&filename);
    // The version tag keeps a stale partial from being resumed into a newer upload.
    let part = fs_dir.join(format!("{filename}.{}.part", version_tag(u)));

    let mut hasher = Md5::new();
    let mut have = 0u64;
    if let Ok(mut f) = File::open(&part) {
        let mut buf = vec![0u8; 1 << 16];
        loop {
            let n = f.read(&mut buf).map_err(err)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            have += n as u64;
        }
    }

    // Asking the server to resume a finished file is an error, so that case goes straight to the check.
    if have == 0 || u.size != Some(have) {
        let resp = api::download(&app.state::<AppState>().client, token, u.id, item.key_id, have).await?;
        let resumed = have > 0 && resp.status() == reqwest::StatusCode::PARTIAL_CONTENT;
        if !resumed {
            hasher = Md5::new();
            have = 0;
        }
        let total = resp.content_length().map(|n| n + have).or(u.size).unwrap_or(0);
        let mut out = tokio::fs::OpenOptions::new().create(true).write(true).append(resumed).truncate(!resumed).open(&part).await.map_err(err)?;
        emit(app, item.game_id, Some(u), have, total, "downloading", None);
        let mut last = Instant::now();
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(err)?;
            hasher.update(&chunk);
            out.write_all(&chunk).await.map_err(err)?;
            have += chunk.len() as u64;
            if last.elapsed() > Duration::from_millis(250) {
                last = Instant::now();
                emit(app, item.game_id, Some(u), have, total, "downloading", None);
            }
        }
        out.flush().await.map_err(err)?;
    }

    let got = format!("{:x}", hasher.finalize());
    if let Some(want) = u.md5_hash.as_deref().filter(|h| !h.is_empty() && !h.eq_ignore_ascii_case(&got)) {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(format!("md5 mismatch (expected {want}, got {got})"));
    }
    tokio::fs::rename(&part, &file).await.map_err(err)?;
    Ok(have)
}

// Unpacks and records a fetched upload, returning a note when it had to stay packed.
async fn store(app: &AppHandle, settings: &Settings, item: &QueueItem, u: &Upload, received: u64) -> Result<Option<String>, String> {
    let st = app.state::<AppState>();
    let root = &settings.download_dir;
    let dir = game_dir(settings, item);
    let filename = sanitize(&u.filename);
    let mut path = dir.join(&filename);
    let mut extracted = false;
    let mut note = None;
    if let Some((kind, stem)) = archive_kind(&filename).filter(|_| settings.extract) {
        emit(app, item.game_id, Some(u), received, received, "extracting", None);
        let (file, dest) = (long_path(&path), long_path(&dir.join(stem)));
        let filter = settings.filter(&item.classification, u.id);
        let archive = file.clone();
        let unpacked = tokio::task::spawn_blocking(move || {
            let is_new = !dest.exists();
            extract(kind, &archive, &dest, &filter).inspect_err(|_| {
                if is_new {
                    let _ = std::fs::remove_dir_all(&dest);
                }
            })
        });
        match unpacked.await.map_err(err)? {
            Ok(()) => {
                if settings.cleanup {
                    tokio::fs::remove_file(&file).await.map_err(err)?;
                }
                path = dir.join(stem);
                extracted = true;
            }
            Err(e) => note = Some(format!("saved, but couldn't unpack: {e}")),
        }
    }

    let _guard = st.manifest_lock.lock().await;
    let mut m = state::load_manifest(root);
    m.insert(u.id, ManifestEntry {
        game_id: item.game_id,
        filename: u.filename.clone(),
        md5_hash: u.md5_hash.clone(),
        updated_at: u.updated_at.clone(),
        build_id: u.build_id,
        path,
        extracted,
    });
    state::save_manifest(root, m)?;
    Ok(note)
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_names() {
        assert_eq!(sanitize("Kenney's Pack: Vol 2?"), "Kenney's Pack_ Vol 2_");
        assert_eq!(sanitize("con"), "_con");
        assert_eq!(sanitize("COM1.zip"), "_COM1.zip");
        assert_eq!(sanitize("Console"), "Console");
        assert_eq!(sanitize("trailing. . "), "trailing");
        assert_eq!(sanitize("   "), "_");
    }

    #[test]
    fn safe_join_blocks_escapes() {
        let d = Path::new("/dl/game");
        assert_eq!(safe_join(d, "a/b.png"), Some(PathBuf::from("/dl/game/a/b.png")));
        assert_eq!(safe_join(d, "a\\b.png"), Some(PathBuf::from("/dl/game/a/b.png")));
        assert_eq!(safe_join(d, "./x"), Some(PathBuf::from("/dl/game/x")));
        assert_eq!(safe_join(d, "../evil"), None);
        assert_eq!(safe_join(d, "/etc/passwd"), None);
        assert_eq!(safe_join(d, "./"), None);
    }

    #[test]
    fn extract_zip_and_tar_skip_traversal() {
        let tmp = std::env::temp_dir().join(format!("itchiass-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let zip_path = tmp.join("a.zip");
        let mut zw = zip::ZipWriter::new(File::create(&zip_path).unwrap());
        let opts = zip::write::SimpleFileOptions::default();
        zw.start_file("sprites/hero.png", opts).unwrap();
        zw.write_all(b"png").unwrap();
        zw.start_file("../evil.txt", opts).unwrap();
        zw.write_all(b"x").unwrap();
        zw.start_file("game.x86_64", opts).unwrap();
        zw.write_all(b"\x7fELF...").unwrap();
        zw.add_directory("Unity/Empty", opts).unwrap();
        zw.start_file("Unity/hero.prefab", opts).unwrap();
        zw.write_all(b"x").unwrap();
        zw.finish().unwrap();
        extract(Kind::Zip, &zip_path, &tmp.join("a"), &Filter::default()).unwrap();
        assert_eq!(std::fs::read(tmp.join("a/sprites/hero.png")).unwrap(), b"png");
        assert!(!tmp.join("evil.txt").exists());
        assert!(tmp.join("a/Unity/hero.prefab").exists() && tmp.join("a/Unity/Empty").exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let runs = |p: &str| tmp.join(p).metadata().unwrap().permissions().mode() & 0o111 != 0;
            assert!(runs("a/game.x86_64") && !runs("a/sprites/hero.png"));
        }

        extract(Kind::Zip, &zip_path, &tmp.join("filtered"), &Filter::new(&["unity".to_string()].into(), "")).unwrap();
        assert!(tmp.join("filtered/sprites/hero.png").exists() && !tmp.join("filtered/Unity").exists());

        let tgz_path = tmp.join("b.tar.gz");
        let gz = flate2::write::GzEncoder::new(File::create(&tgz_path).unwrap(), flate2::Compression::fast());
        let mut tw = tar::Builder::new(gz);
        let mut h = tar::Header::new_gnu();
        h.set_size(3);
        h.set_cksum();
        tw.append_data(&mut h, "dir/tile.png", &b"abc"[..]).unwrap();
        tw.into_inner().unwrap().finish().unwrap();
        extract(Kind::TarGz, &tgz_path, &tmp.join("b"), &Filter::default()).unwrap();
        assert_eq!(std::fs::read(tmp.join("b/dir/tile.png")).unwrap(), b"abc");

        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn archive_kinds() {
        assert_eq!(archive_kind("Pack.TAR.GZ"), Some((Kind::TarGz, "Pack")));
        assert_eq!(archive_kind("a.7z"), Some((Kind::SevenZ, "a")));
        assert_eq!(archive_kind("a.rar"), Some((Kind::Rar, "a")));
        assert_eq!(archive_kind("a.png"), None);
    }
}
