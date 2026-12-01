//! What Program.cs decides at startup: the storage directory, the shipped assets and the settings the C# server read
//! from its configuration (`Storage:Directory`, `Capture:Debug`, `Capture:AutoStart`, `AlbionLab:Url`).

use crate::backend::{CaptureBackend, SystemCapture};
use meter_core::catalog::CombatSourceData;
use meter_core::maps::{MapCatalog, MapCatalogData, MobDefinition};
use meter_core::CombatSourceCatalog;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Unix microseconds; the wall clock outside tests.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

pub fn system_clock() -> Clock {
    Arc::new(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_micros() as i64))
}

#[derive(Clone)]
pub struct Config {
    pub storage: PathBuf,
    /// The shipped `combat.json` and `maps.json` (`assets` next to the executable).
    pub assets: Option<PathBuf>,
    pub debug: bool,
    pub auto_start: bool,
    /// The AlbionLab address; `None` is albionlab.app.
    pub lab_server: Option<String>,
    /// Run the AlbionLab publish loop (off in tests that must not touch the network).
    pub lab: bool,
    /// Look for the installed game at startup and import its catalogs when it is another patch than the active
    /// combat catalog (off in tests and tools, whose catalogs are the fixtures').
    pub refresh_game_data: bool,
    /// The weapon icon render service; `None` is render.albiononline.com.
    pub icon_service: Option<String>,
    pub version: String,
    pub capture: Arc<dyn CaptureBackend>,
    pub clock: Clock,
    /// How long a dropped capture waits before it is opened again (`RestartLater`).
    pub reconnect_delay: Duration,
    /// Frames the capture thread may queue ahead of the engine before it drops and counts.
    pub channel_capacity: usize,
}

impl Config {
    /// The configuration the C# server would read from this environment and command line: `Storage__Directory`,
    /// `Capture__Debug`, `Capture__AutoStart` and `AlbionLab__Url` environment variables, or `--Storage:Directory=…`
    /// style arguments, which win.
    pub fn from_environment(version: &str, args: &[String]) -> Self {
        let setting = |key: &str| {
            let argument = format!("--{key}");
            let mut value = std::env::var(key.replace(':', "__")).ok();
            for (index, arg) in args.iter().enumerate() {
                if let Some(rest) = arg.strip_prefix(&argument) {
                    if let Some(inline) = rest.strip_prefix('=') {
                        value = Some(inline.to_owned());
                    } else if rest.is_empty() {
                        value = args.get(index + 1).cloned();
                    }
                }
            }
            value
        };
        let flag = |key: &str| setting(key).is_some_and(|value| value.eq_ignore_ascii_case("true"));
        let storage = setting("Storage:Directory").map(PathBuf::from);
        Self {
            storage: meter_store::paths::storage_directory(storage.as_deref()),
            assets: shipped_assets(),
            debug: flag("Capture:Debug"),
            auto_start: flag("Capture:AutoStart"),
            lab_server: setting("AlbionLab:Url"),
            lab: true,
            refresh_game_data: true,
            icon_service: None,
            version: version.to_owned(),
            capture: Arc::new(SystemCapture),
            clock: system_clock(),
            reconnect_delay: Duration::from_secs(3),
            channel_capacity: 4096,
        }
    }

    /// A configuration for one storage directory and no shipped assets; for tools and tests.
    pub fn new(storage: impl Into<PathBuf>, capture: Arc<dyn CaptureBackend>) -> Self {
        Self {
            storage: storage.into(),
            assets: None,
            debug: false,
            auto_start: false,
            lab_server: None,
            lab: false,
            refresh_game_data: false,
            icon_service: None,
            version: "0.0.0".into(),
            capture,
            clock: system_clock(),
            reconnect_delay: Duration::from_secs(3),
            channel_capacity: 4096,
        }
    }

    pub(crate) fn captures_directory(&self) -> PathBuf {
        meter_store::paths::captures_directory(&self.storage)
    }

    /// The imported catalog, written over the shipped one.
    pub(crate) fn maps_path(&self) -> PathBuf {
        self.storage.join("assets").join("maps.json")
    }

    /// The combat catalog imported from the installed game, written over the shipped one.
    pub(crate) fn combat_path(&self) -> PathBuf {
        self.storage.join("assets").join("combat.json")
    }

    /// The combat catalog of the installed game when one was imported and still reads, else the shipped one. The
    /// spell and item indexes in the packets are positions in the installed game's files, so a catalog of its patch
    /// attributes correctly where the shipped one, of the patch the meter was built with, would not.
    pub fn combat_catalog(&self) -> Option<CombatSourceCatalog> {
        CombatSourceCatalog::load(self.combat_path()).or_else(|| CombatSourceCatalog::load(self.assets.as_ref()?.join("combat.json")))
    }

    /// `CombatSourceCatalog.Load(assets/combat.json) ?? new(...)`.
    pub(crate) fn load_sources(&self) -> CombatSourceCatalog {
        self.combat_catalog().unwrap_or_else(|| CombatSourceCatalog::new(CombatSourceData { version: "unknown".into(), items: vec![], spells: vec![] }))
    }

    /// `MapCatalog`: the imported `maps.json` in the storage directory, else the shipped one.
    pub(crate) fn load_maps(&self) -> MapCatalog {
        let imported = self.maps_path();
        let path = if imported.exists() { Some(imported) } else { self.assets.as_ref().map(|assets| assets.join("maps.json")) };
        let mut data: Option<MapCatalogData> = path.filter(|path| path.exists()).and_then(|path| std::fs::read_to_string(path).ok()).and_then(|text| serde_json::from_str(&text).ok());
        // A catalog imported before mobs were read (or the shipped maps.json) takes the shipped mobs.
        if let Some(data) = &mut data
            && data.mobs.is_none()
        {
            data.mobs = self.shipped_mobs();
        }
        // Likewise the Portuguese item names, read by an import only since they were added.
        if let Some(data) = &mut data
            && data.item_names_pt.is_none()
        {
            data.item_names_pt = self.shipped_item_names();
        }
        MapCatalog::new(data)
    }

    /// `assets/item-names-pt.json`: the Portuguese item names of the game version the meter was built with.
    pub(crate) fn shipped_item_names(&self) -> Option<std::collections::BTreeMap<String, String>> {
        let text = std::fs::read_to_string(self.assets.as_ref()?.join("item-names-pt.json")).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// `assets/mobs.json`: the mobs of the game version the meter was built with.
    pub(crate) fn shipped_mobs(&self) -> Option<Vec<MobDefinition>> {
        let text = std::fs::read_to_string(self.assets.as_ref()?.join("mobs.json")).ok()?;
        serde_json::from_str(&text).ok()
    }
}

/// `assets` next to the executable (the installer copies assets/game-data there); a development build also finds
/// the repository's `assets/game-data`.
fn shipped_assets() -> Option<PathBuf> {
    let has = |directory: &Path| directory.join("combat.json").exists() || directory.join("maps.json").exists();
    let exe = std::env::current_exe().ok().and_then(|exe| exe.parent().map(Path::to_path_buf));
    let mut candidates: Vec<PathBuf> = exe.iter().flat_map(|directory| [directory.join("assets"), directory.join("assets").join("game-data")]).collect();
    if cfg!(debug_assertions) {
        candidates.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../assets/game-data"));
    }
    candidates.into_iter().find(|directory| has(directory))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::SystemCapture;

    fn catalog_json(version: &str) -> String {
        format!(r#"{{"version":"{version}","items":[],"spells":[]}}"#)
    }

    fn config(name: &str) -> Config {
        let directory = std::env::temp_dir().join(format!("meter-config-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        let assets = directory.join("shipped");
        std::fs::create_dir_all(&assets).unwrap();
        std::fs::write(assets.join("combat.json"), catalog_json("shipped-1.32.030")).unwrap();
        let mut config = Config::new(directory.join("storage"), Arc::new(SystemCapture));
        config.assets = Some(assets);
        config
    }

    #[test]
    fn an_imported_combat_catalog_is_preferred_to_the_shipped_one() {
        let config = config("imported");
        assert_eq!(config.load_sources().version(), "shipped-1.32.030");
        std::fs::create_dir_all(config.combat_path().parent().unwrap()).unwrap();
        std::fs::write(config.combat_path(), catalog_json("installed-1.32.050")).unwrap();
        assert_eq!(config.load_sources().version(), "installed-1.32.050");
    }

    #[test]
    fn an_imported_combat_catalog_that_does_not_read_falls_back_to_the_shipped_one() {
        let config = config("broken");
        std::fs::create_dir_all(config.combat_path().parent().unwrap()).unwrap();
        std::fs::write(config.combat_path(), "{\"version\":").unwrap();
        assert_eq!(config.load_sources().version(), "shipped-1.32.030");
        // Neither readable: the empty catalog the C# server started with.
        let mut none = config.clone();
        none.assets = None;
        assert_eq!(none.load_sources().version(), "unknown");
    }
}
