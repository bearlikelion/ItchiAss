use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use serde::Serialize;

use crate::downloads::{archive_kind, long_path, sanitize};
use crate::state::{self, Settings};

struct Engine {
    name: &'static str,
    words: &'static [&'static str],
    types: &'static [&'static str],
}

// Only types no other tool uses: .anim, .shader and .cs are left out because Godot has them too.
const ENGINES: [Engine; 3] = [
    Engine {
        name: "unity",
        words: &["unity", "urp", "hdrp"],
        types: &[
            "unitypackage", "unity", "prefab", "mat", "meta", "asset", "controller", "overridecontroller", "shadergraph", "shadersubgraph",
            "physicmaterial", "asmdef", "asmref", "spriteatlas", "terrainlayer", "lighting", "inputactions", "playable",
        ],
    },
    Engine {
        name: "unreal",
        words: &["unreal", "ue4", "ue5"],
        types: &["uasset", "umap", "uproject", "uplugin", "uexp", "ubulk", "upk"],
    },
    Engine {
        name: "godot",
        words: &["godot"],
        types: &["godot", "tscn", "scn", "tres", "gd", "gdshader", "gdshaderinc", "gdextension", "import", "uid"],
    },
];

const CONTENT: [&str; 15] =
    ["fbx", "glb", "gltf", "obj", "blend", "dae", "stl", "png", "svg", "psd", "aseprite", "wav", "ogg", "mp3", "texture"];

// Which engines and content a file or folder name mentions.
fn labels(name: &str) -> BTreeSet<&'static str> {
    let mut spaced = String::new();
    let mut prev = ' ';
    for c in name.chars() {
        if prev.is_lowercase() && c.is_uppercase() {
            spaced.push(' ');
        }
        spaced.push(c);
        prev = c;
    }
    let spaced = spaced.to_lowercase();
    spaced
        .split(|c: char| !c.is_alphanumeric())
        .filter_map(|w| {
            let engine = ENGINES.iter().find(|e| e.words.iter().any(|p| w.starts_with(p))).map(|e| e.name);
            let word = if w == "blender" { "blend" } else { w.strip_suffix('s').unwrap_or(w) };
            engine.or_else(|| (w == "ue").then_some("unreal")).or_else(|| CONTENT.into_iter().find(|c| *c == word))
        })
        .collect()
}

fn extension(name: &str) -> String {
    Path::new(name).extension().unwrap_or_default().to_string_lossy().to_lowercase()
}

// Built Unity and Mac apps carry engine files they need to run.
fn is_app(dir: &str) -> bool {
    dir.ends_with(".app") || dir.ends_with("_Data")
}

#[derive(Clone, Default)]
pub struct Filter {
    labels: BTreeSet<String>,
    types: BTreeSet<String>,
}

impl Filter {
    pub fn new(engines: &BTreeSet<String>, types: &str) -> Self {
        let mut types: BTreeSet<String> =
            types.split(|c: char| !c.is_alphanumeric()).filter(|t| !t.is_empty()).map(str::to_lowercase).collect();
        let labels = engines.union(&types).cloned().collect();
        types.extend(ENGINES.iter().filter(|e| engines.contains(e.name)).flat_map(|e| e.types).map(|t| t.to_string()));
        Self { labels, types }
    }

    pub fn is_empty(&self) -> bool {
        self.types.is_empty()
    }

    // "Pack_Unity" is unwanted without Unity, "Pack_Unity_FBX" is not.
    fn only_unwanted(&self, name: &str) -> bool {
        let found = labels(name);
        !found.is_empty() && found.iter().all(|l| self.labels.contains(*l))
    }

    pub fn skips_upload(&self, filename: &str, display_name: &str) -> bool {
        self.types.contains(&extension(filename))
            || archive_kind(filename).is_some_and(|(_, stem)| self.only_unwanted(&format!("{stem} {display_name}")))
    }

    fn skips_dir(&self, name: &str) -> bool {
        let ext = extension(name);
        let is_bundle = !ext.is_empty() && ext.chars().all(char::is_alphabetic);
        !is_bundle && self.only_unwanted(name)
    }

    // For a path inside an archive.
    pub fn skips_entry(&self, path: &str) -> bool {
        let mut parts: Vec<&str> = path.split(['/', '\\']).filter(|p| !p.is_empty()).collect();
        let file = parts.pop().unwrap_or("");
        for dir in parts {
            if is_app(dir) {
                return false;
            }
            if self.skips_dir(dir) {
                return true;
            }
        }
        self.skips_upload(file, "")
    }

    // Adds what is unwanted under dir to junk, and returns whether that is everything in it.
    fn sweep(&self, dir: &Path, all: bool, junk: &mut Junk) -> bool {
        let Ok(entries) = std::fs::read_dir(long_path(dir)) else { return false };
        let mut everything = true;
        for entry in entries {
            let Ok((entry, kind)) = entry.and_then(|e| e.file_type().map(|t| (e, t))) else {
                everything = false;
                continue;
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = dir.join(entry.file_name());
            if kind.is_dir() {
                let (paths, files) = (junk.paths.len(), junk.files);
                let whole = (all || !is_app(&name)) && self.sweep(&path, all || self.skips_dir(&name), junk);
                if whole && junk.files > files {
                    junk.paths.truncate(paths);
                    junk.paths.push(path);
                }
                everything &= whole;
            } else if all || (kind.is_file() && self.skips_upload(&name, "")) {
                junk.files += 1;
                junk.bytes += entry.metadata().map_or(0, |m| m.len());
                junk.paths.push(path);
            } else {
                everything = false;
            }
        }
        everything
    }
}

#[derive(Serialize, Clone, Default)]
pub struct Junk {
    pub upload_id: u64,
    pub game_id: u64,
    pub filename: String,
    pub whole: bool,
    pub files: u64,
    pub bytes: u64,
    pub paths: Vec<PathBuf>,
}

// Unwanted files among the app's own downloads. Items missing from kinds are left alone.
pub fn find_junk(settings: &Settings, kinds: &HashMap<u64, String>) -> Vec<Junk> {
    let root = &settings.download_dir;
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    for (id, e) in state::load_present(root) {
        let Some(kind) = kinds.get(&e.game_id) else { continue };
        let filter = settings.filter(kind, id);
        let inside = e.path.strip_prefix(root).is_ok_and(|p| p.components().next().is_some() && p.components().all(|c| matches!(c, Component::Normal(_))));
        if filter.is_empty() || !inside || !seen.insert(e.path.clone()) {
            continue;
        }
        let whole = filter.skips_upload(&e.filename, "");
        let mut junk = Junk { upload_id: id, game_id: e.game_id, whole, ..Junk::default() };
        if long_path(&e.path).is_dir() {
            filter.sweep(&e.path, whole, &mut junk);
        }
        if whole {
            junk.paths = vec![e.path.clone()];
            let archive = e.path.with_file_name(sanitize(&e.filename));
            if let Ok(m) = long_path(&archive).metadata() && m.is_file() {
                junk.files += 1;
                junk.bytes += m.len();
                if archive != e.path {
                    junk.paths.push(archive);
                }
            }
        }
        junk.filename = e.filename;
        if !junk.paths.is_empty() {
            found.push(junk);
        }
    }
    found
}

pub fn delete_junk(root: &Path, items: &[Junk]) -> Result<(), String> {
    let mut errors = Vec::new();
    for item in items {
        for path in &item.paths {
            let p = long_path(path);
            let gone = if p.is_dir() && !p.is_symlink() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
            if let Err(e) = gone {
                errors.push(format!("{}: {e}", path.display()));
            }
        }
        // Only succeeds on empty folders, so other downloads in the same place are safe.
        let mut parent = item.paths.first().filter(|_| item.whole).and_then(|p| p.parent());
        while let Some(dir) = parent.filter(|d| *d != root && d.starts_with(root)) {
            if std::fs::remove_dir(long_path(dir)).is_err() {
                break;
            }
            parent = dir.parent();
        }
    }
    match errors.first() {
        Some(e) => Err(format!("Couldn't delete {} of the files. {e}", errors.len())),
        None => Ok(()),
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Manifest, ManifestEntry};

    fn filter(engines: &[&str], types: &str) -> Filter {
        Filter::new(&engines.iter().map(|e| e.to_string()).collect(), types)
    }

    #[test]
    fn upload_names() {
        let f = filter(&["unity", "unreal"], "");
        for name in [
            "POLY_FantasyVillage_Unity.unitypackage",
            "FBX pack.unitypackage",
            "slavica-unity.zip",
            "Unity.zip",
            "DungeonPackUnity2021.zip",
            "psx-look-unreal-5-6.zip",
            "Kit_UE5.7z",
            "Medieval Village MegaKit[Unity URP].zip",
        ] {
            assert!(f.skips_upload(name, ""), "{name}");
        }
        for name in [
            "slavica-godot.zip",
            "Pack (Unity, Godot).zip",
            "bridges-fbx-unity.zip",
            "community_pack.zip",
            "Blue Fuel.zip",
            "GLB.zip",
            "Assets.zip",
            "idle.anim",
            "Unity Manual.pdf",
        ] {
            assert!(!f.skips_upload(name, ""), "{name}");
        }
        assert!(f.skips_upload("v2.zip", "Unity version"));
        assert!(!f.skips_upload("v2.zip", "Unity + FBX"));
        assert!(!filter(&[], "").skips_upload("Unity.zip", ""));

        let f = filter(&[], ".OBJ, blend");
        assert!(f.skips_upload("low_poly_guns_obj.zip", ""));
        assert!(f.skips_upload("Cars.blend", ""));
        assert!(!f.skips_upload("Blender_textures.zip", ""));
        assert!(!f.skips_upload("low_poly_guns_fbx.zip", ""));
    }

    #[test]
    fn archive_entries() {
        let f = filter(&["unity", "unreal"], "");
        assert!(f.skips_entry("Pack/Unity/hero.fbx"));
        assert!(f.skips_entry("Pack\\Normals-UnrealEngine\\n.png"));
        assert!(f.skips_entry("Pack/Content/Rock.uasset"));
        assert!(f.skips_entry("Pack/hero.fbx.meta"));
        assert!(f.skips_entry("Pack/Engine Projects/Unity.zip"));
        assert!(!f.skips_entry("Pack/FBX (Unity)/hero.fbx"));
        assert!(!f.skips_entry("Pack/glTF (Godot-Unreal)/hero.gltf"));
        assert!(!f.skips_entry("Tool.app/Contents/PlugIns/dracodec_unity.bundle/x"));
        assert!(!f.skips_entry("Demo_Data/UnitySubsystems/a.json"));
    }

    #[test]
    fn cleans_only_unwanted_files() {
        let root = std::env::temp_dir().join(format!("itchiass-junk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let put = |p: &str| {
            let p = root.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"1234").unwrap();
        };
        put("A/Pack/pack/hero.glb");
        put("A/Pack/pack/hero.glb.meta");
        put("A/Pack/pack/Unity/hero.fbx");
        put("A/Pack/pack/Content/Maps/a.umap");
        put("A/Only/pack-unity/readme.txt");
        put("A/Only/pack-unity.zip");
        put("A/Kept/unity/x.prefab");
        put("A/Game/game/x.asset");
        put("A/Unknown/x.unitypackage");
        put("mine/own.unitypackage");

        let entries = [
            (1, "pack.zip", "A/Pack/pack"),
            (2, "pack-unity.zip", "A/Only/pack-unity"),
            (3, "unity.zip", "A/Kept/unity"),
            (4, "game.zip", "A/Game/game"),
            (5, "x.unitypackage", "A/Unknown/x.unitypackage"),
            (6, "evil.unitypackage", "../evil"),
        ];
        let mut m = Manifest::new();
        for (id, name, path) in entries {
            let (md5_hash, updated_at, build_id) = (None, None, None);
            m.insert(id, ManifestEntry { game_id: id, filename: name.into(), md5_hash, updated_at, build_id, path: path.into(), extracted: true });
        }
        state::save_manifest(&root, m).unwrap();
        let settings = Settings {
            download_dir: root.clone(),
            skip_engines: ["unity".to_string(), "unreal".to_string()].into(),
            keep_uploads: [3].into(),
            ..Settings::default()
        };
        let kinds = [(1, "assets"), (2, "assets"), (3, "assets"), (4, "game"), (6, "assets")].map(|(id, k)| (id, k.to_string())).into();

        let junk = find_junk(&settings, &kinds);
        assert_eq!(junk.iter().map(|j| (j.upload_id, j.whole, j.files, j.bytes)).collect::<Vec<_>>(), [(1, false, 3, 12), (2, true, 2, 8)]);
        let mut paths = junk[0].paths.clone();
        paths.sort();
        assert_eq!(paths, ["Content", "Unity", "hero.glb.meta"].map(|p| root.join("A/Pack/pack").join(p)));

        delete_junk(&root, &junk).unwrap();
        for gone in ["A/Pack/pack/Unity", "A/Pack/pack/Content", "A/Pack/pack/hero.glb.meta", "A/Only"] {
            assert!(!root.join(gone).exists(), "{gone}");
        }
        for kept in ["A/Pack/pack/hero.glb", "A/Kept/unity/x.prefab", "A/Game/game/x.asset", "A/Unknown/x.unitypackage", "mine/own.unitypackage"] {
            assert!(root.join(kept).exists(), "{kept}");
        }
        assert!(find_junk(&settings, &kinds).is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
