use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, Semaphore};

use crate::api::Upload;
use crate::downloads::long_path;
use crate::filter::{Filter, Junk};

pub fn err<E: std::fmt::Display>(e: E) -> String {
    e.to_string()
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Settings {
    pub token: Option<String>,
    pub download_dir: PathBuf,
    pub parallel: usize,
    pub extract: bool,
    pub cleanup: bool,
    pub by_creator: bool,
    pub check_on_launch: bool,
    pub skip_uploads: BTreeSet<u64>,
    pub keep_uploads: BTreeSet<u64>,
    pub skip_engines: BTreeSet<String>,
    pub skip_types: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            token: None,
            download_dir: PathBuf::new(),
            parallel: 3,
            extract: true,
            cleanup: true,
            by_creator: true,
            check_on_launch: true,
            skip_uploads: BTreeSet::new(),
            keep_uploads: BTreeSet::new(),
            skip_engines: BTreeSet::new(),
            skip_types: String::new(),
        }
    }
}

impl Settings {
    pub fn load(path: &Path) -> Self {
        std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(err)?;
        }
        write_atomic(path, &serde_json::to_vec_pretty(self).map_err(err)?)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(err)?;
        }
        Ok(())
    }

    // What to leave out of an upload. Games need their engine files to run, and hand picked files stay whole.
    pub fn filter(&self, classification: &str, upload_id: u64) -> Filter {
        if classification == "game" || self.keep_uploads.contains(&upload_id) {
            Filter::default()
        } else {
            Filter::new(&self.skip_engines, &self.skip_types)
        }
    }

    pub fn wants(&self, u: &Upload, classification: &str) -> bool {
        u.downloadable()
            && !self.skip_uploads.contains(&u.id)
            && !self.filter(classification, u.id).skips_upload(&u.filename, u.display_name.as_deref().unwrap_or(""))
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ManifestEntry {
    pub game_id: u64,
    pub filename: String,
    pub md5_hash: Option<String>,
    pub updated_at: Option<String>,
    pub build_id: Option<u64>,
    pub path: PathBuf,
    pub extracted: bool,
}

pub type Manifest = BTreeMap<u64, ManifestEntry>;

pub fn manifest_path(root: &Path) -> PathBuf {
    root.join(".itchiass.json")
}

pub fn load_manifest(root: &Path) -> Manifest {
    let mut m: Manifest = std::fs::read(manifest_path(root)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    for e in m.values_mut() {
        e.path = root.join(&e.path);
    }
    m
}

// Entries whose files are still on disk.
pub fn load_present(root: &Path) -> Manifest {
    let mut m = load_manifest(root);
    m.retain(|_, e| long_path(&e.path).exists());
    m
}

// Paths are stored relative to root so the download folder can be moved.
pub fn save_manifest(root: &Path, mut m: Manifest) -> Result<(), String> {
    for e in m.values_mut() {
        if let Ok(rel) = e.path.strip_prefix(root) {
            e.path = rel.to_path_buf();
        }
    }
    std::fs::create_dir_all(root).map_err(err)?;
    write_atomic(&manifest_path(root), &serde_json::to_vec_pretty(&m).map_err(err)?)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes).map_err(err)?;
    std::fs::rename(&tmp, path).map_err(err)
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    None,
    Downloaded,
    Update,
}

pub fn is_current(u: &Upload, m: &Manifest) -> bool {
    m.get(&u.id).is_some_and(|e| e.updated_at == u.updated_at && e.md5_hash == u.md5_hash && e.build_id == u.build_id)
}

pub fn has_any(game_id: u64, m: &Manifest) -> bool {
    m.values().any(|e| e.game_id == game_id)
}

pub fn status(game_id: u64, uploads: &[Upload], m: &Manifest, wants: impl Fn(&Upload) -> bool) -> Status {
    if !has_any(game_id, m) {
        Status::None
    } else if uploads.iter().filter(|u| wants(u)).all(|u| is_current(u, m)) {
        Status::Downloaded
    } else {
        Status::Update
    }
}

// Game id and upload id, with upload 0 for looking up a game's files.
pub type JobId = (u64, u64);

pub struct AppState {
    pub client: reqwest::Client,
    pub settings: Mutex<Settings>,
    pub settings_path: PathBuf,
    pub library_cache: PathBuf,
    pub manifest_lock: tokio::sync::Mutex<()>,
    pub sem: Mutex<(usize, Arc<Semaphore>)>,
    pub jobs: Mutex<HashMap<JobId, Arc<Notify>>>,
    pub junk: Mutex<Vec<Junk>>,
}

impl AppState {
    pub fn settings(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    pub fn token(&self) -> Result<String, String> {
        self.settings().token.ok_or_else(|| "Not logged in".to_string())
    }

    // The job's cancel signal, or None when it is already running.
    pub fn start_job(&self, id: JobId) -> Option<Arc<Notify>> {
        match self.jobs.lock().unwrap().entry(id) {
            Entry::Occupied(_) => None,
            Entry::Vacant(e) => Some(e.insert(Arc::default()).clone()),
        }
    }

    pub fn end_job(&self, id: JobId) {
        self.jobs.lock().unwrap().remove(&id);
    }

    pub fn semaphore(&self, parallel: usize) -> Arc<Semaphore> {
        let mut s = self.sem.lock().unwrap();
        if s.0 != parallel {
            *s = (parallel, Arc::new(Semaphore::new(parallel.max(1))));
        }
        s.1.clone()
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn upload(id: u64, updated_at: &str) -> Upload {
        Upload {
            id,
            filename: format!("{id}.zip"),
            size: None,
            md5_hash: Some("abc".into()),
            updated_at: Some(updated_at.into()),
            build_id: None,
            storage: Some("hosted".into()),
            display_name: None,
        }
    }

    fn entry(game_id: u64, updated_at: &str) -> ManifestEntry {
        ManifestEntry {
            game_id,
            filename: String::new(),
            md5_hash: Some("abc".into()),
            updated_at: Some(updated_at.into()),
            build_id: None,
            path: PathBuf::new(),
            extracted: false,
        }
    }

    #[test]
    fn status_cases() {
        let mut m = Manifest::new();
        let mut s = Settings::default();
        let check = |s: &Settings, uploads: &[Upload], m: &Manifest| status(1, uploads, m, |u| s.wants(u, "assets"));
        assert_eq!(check(&s, &[upload(10, "a")], &m), Status::None);

        m.insert(10, entry(1, "a"));
        assert_eq!(check(&s, &[upload(10, "a")], &m), Status::Downloaded);
        assert_eq!(check(&s, &[upload(10, "b")], &m), Status::Update);
        assert_eq!(check(&s, &[upload(10, "a"), upload(11, "a")], &m), Status::Update);

        let mut external = upload(12, "a");
        external.storage = Some("external".into());
        assert_eq!(check(&s, &[upload(10, "a"), external], &m), Status::Downloaded);

        let mut unity = upload(13, "a");
        unity.filename = "pack.unitypackage".into();
        let both = [upload(10, "a"), unity];
        assert_eq!(check(&s, &both, &m), Status::Update);
        s.skip_engines.insert("unity".into());
        assert_eq!(check(&s, &both, &m), Status::Downloaded);
        s.keep_uploads.insert(13);
        assert_eq!(check(&s, &both, &m), Status::Update);

        s.skip_uploads.insert(11);
        assert_eq!(check(&s, &[upload(10, "a"), upload(11, "a")], &m), Status::Downloaded);
    }

    #[test]
    fn manifest_survives_moves_and_notices_deletions() {
        let tmp = std::env::temp_dir().join(format!("itchiass-manifest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let (old, new) = (tmp.join("old"), tmp.join("new"));
        std::fs::create_dir_all(old.join("here")).unwrap();
        let mut m = Manifest::new();
        for (id, name) in [(1, "here"), (2, "gone")] {
            m.insert(id, ManifestEntry { path: old.join(name), ..entry(id, "a") });
        }
        save_manifest(&old, m).unwrap();
        std::fs::rename(&old, &new).unwrap();

        assert_eq!(load_manifest(&new).len(), 2);
        let present = load_present(&new);
        assert_eq!(present.keys().copied().collect::<Vec<_>>(), [1]);
        assert_eq!(present[&1].path, new.join("here"));
        std::fs::remove_dir_all(&tmp).unwrap();
    }
}
