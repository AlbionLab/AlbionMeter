//! Everything that waits on a disk or a network, on tokio: the history store (one job at a time, in the order the
//! engine sent them), the local character files, AlbionLab, weapon icons, the game catalog import and history files.

use crate::config::Config;
use crate::engine::Input;
use crate::feed::{self, FeedEvent};
use crate::resolve;
use crate::{Publisher, Shared};
use meter_core::cs::{CsMap, Guid};
use meter_core::dungeon::DungeonRunSnapshot;
use meter_core::catalog::CombatSourceData;
use meter_core::maps::{MapCatalog, MapCatalogData};
use meter_core::observation::combat::{self as core_identity, KnownPlayer};
use meter_core::observation::local::LocalCharacterSnapshot;
use meter_core::observation::roster::PartyRosterSnapshot;
use meter_core::{CombatSnapshot, CombatSourceCatalog};
use meter_lab::{AlbionLabService, LabContext, WeaponIconCache};
use meter_store::{CaptureSettings, CharacterContextStore, EncounterStore, HistoryArchive};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// What a new live analysis starts from: the identities the history knows and the local character files
/// (`CreateLiveAnalysis`). Read once at startup, before the first capture needs them.
#[derive(Default)]
pub(crate) struct Seeds {
    pub characters: Vec<(Guid, core_identity::KnownCharacter)>,
    pub skills: Vec<(i32, CsMap<i32, i32>)>,
    pub character: Option<LocalCharacterSnapshot>,
    pub party: Option<PartyRosterSnapshot>,
    pub players: Vec<KnownPlayer>,
}

pub(crate) struct Identities {
    pub characters: CsMap<Guid, core_identity::KnownCharacter>,
    pub unidentified: Vec<core_identity::UnidentifiedPlayer>,
    pub sightings: Vec<core_identity::IdentitySighting>,
    pub skills: Option<CsMap<i32, CsMap<i32, i32>>>,
    pub timeline: Option<Vec<core_identity::IdentityTimelineEntry>>,
}

pub(crate) enum StoreJob {
    SaveEncounter(Box<CombatSnapshot>, bool),
    SaveDungeon(Arc<DungeonRunSnapshot>),
    Identities(Box<Identities>),
    Character(Value),
    Party(Value),
    Players(Value, Vec<Value>),
    SaveDevice(String),
    /// `Reserve`: the captures folder exists, and without debug the legacy recordings are gone.
    PrepareCaptures,
    /// The runs of the live capture, to list before the saved ones.
    Dungeons(Vec<meter_store::DungeonSummary>),
    Dungeon(String),
    /// Deletes a saved run, then lists the runs again (the live ones first, as `Dungeons`).
    DeleteDungeon(String, Vec<meter_store::DungeonSummary>),
    Export { dungeon: Option<String>, to: PathBuf },
    Import(PathBuf),
    /// Answered once every job sent before it is done.
    Barrier(tokio::sync::oneshot::Sender<()>),
}

/// A save serializes a whole record to one multi-MB string; glibc keeps such freed blocks in the thread's arena, so the
/// store hands them back after each save (on its own thread, off the engine's).
fn release_freed_memory() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: malloc_trim only returns free heap pages to the system.
    unsafe {
        libc::malloc_trim(0);
    }
}

fn uuid(id: &Guid) -> Uuid {
    Uuid::parse_str(&id.to_string()).unwrap_or_default()
}

fn guid(id: &Uuid) -> Guid {
    Guid::parse(&id.to_string()).unwrap_or_default()
}

/// Opens the history and reads what the engine starts from.
pub(crate) fn open_store(config: &Config) -> (Arc<EncounterStore>, Arc<CharacterContextStore>, Seeds) {
    let store = EncounterStore::open(&config.storage, config.debug).unwrap_or_else(|error| panic!("The history at {} could not be opened: {error}", config.storage.display()));
    let context = CharacterContextStore::open(&config.storage);
    let mut characters: Vec<(Guid, core_identity::KnownCharacter)> = store
        .known_characters()
        .unwrap_or_default()
        .iter()
        .map(|(id, character)| {
            (guid(id), core_identity::KnownCharacter { name: character.name.clone(), equipment: character.equipment.as_ref().map(|equipment| equipment.as_slice().into()), skills: character.skills.clone() })
        })
        .collect();
    characters.sort_by_key(|(id, _)| id.to_string());
    let mut skills: Vec<(i32, CsMap<i32, i32>)> = store.known_skill_weapons().unwrap_or_default().into_iter().map(|(skill, weapons)| (skill, weapons.into_iter().collect())).collect();
    skills.sort_by_key(|(skill, _)| *skill);
    let character_value = context.snapshot();
    let character: Option<LocalCharacterSnapshot> = character_value.clone().and_then(|value| serde_json::from_value(value).ok());
    let players = character_value.map(|value| context.recent_players(&value)).unwrap_or_default().into_iter().filter_map(|value| serde_json::from_value(value).ok()).collect();
    let party = context.party().and_then(|value| serde_json::from_value(value).ok());
    (Arc::new(store), Arc::new(context), Seeds { characters, skills, character, party, players })
}

struct StoreWorker {
    config: Config,
    shared: Arc<Shared>,
    publish: Publisher,
    store: Arc<EncounterStore>,
    context: Arc<CharacterContextStore>,
    listed: Option<Vec<meter_store::DungeonSummary>>,
}

impl StoreWorker {
    fn run(&mut self, job: StoreJob) {
        let report = |what: &str, result: meter_store::Result<()>| {
            if let Err(error) = result {
                eprintln!("{what}: {error}");
            }
        };
        match job {
            StoreJob::SaveEncounter(snapshot, allow_empty) => {
                // `snapshot with { Status = "completed", Full = true }`, written straight to its JSON text.
                let mut snapshot = *snapshot;
                snapshot.status = "completed".into();
                snapshot.full = true;
                let summary = meter_store::EncounterSummary {
                    id: snapshot.id.clone(),
                    started_at: meter_store::DateTimeOffset::from_unix_milliseconds(snapshot.started_at.unix_milliseconds()),
                    duration: snapshot.elapsed_seconds,
                    damage: snapshot.total_damage,
                    healing: snapshot.total_healing,
                    members: (snapshot.members.len() + snapshot.former_members.as_ref().map_or(0, Vec::len)) as i32,
                    mode: snapshot.mode.clone(),
                    location: snapshot.location.as_ref().and_then(|location| serde_json::to_value(location).ok()),
                };
                report("Failed to save the encounter", self.store.save_encounter(&snapshot, &summary, snapshot.event_count, allow_empty));
                release_freed_memory();
            }
            StoreJob::SaveDungeon(run) => {
                let summary = crate::resolve::dungeon_summary(&run);
                report("Failed to save the dungeon run", self.store.save_dungeon_run(&*run, &summary, run.totals.event_count, true));
                release_freed_memory();
            }
            StoreJob::Identities(identities) => {
                // Identity evidence that cannot be written is learned again from the next save.
                let _ = self.identities(&identities);
            }
            StoreJob::Character(value) => self.context.observe(&value),
            StoreJob::Party(value) => self.context.observe_party(&value),
            StoreJob::Players(character, players) => self.context.observe_players(&character, &players),
            StoreJob::SaveDevice(device) => {
                let _ = CaptureSettings { device: Some(device) }.save(&self.config.storage);
            }
            StoreJob::PrepareCaptures => {
                let directory = self.config.captures_directory();
                let _ = std::fs::create_dir_all(&directory);
                if !self.config.debug {
                    meter_capture::storage::remove_legacy_recordings(&directory);
                }
            }
            StoreJob::Dungeons(current) => self.dungeons(current, false),
            StoreJob::DeleteDungeon(id, current) => {
                report("Failed to delete the dungeon run", self.store.delete_dungeon(&id).map(|_| ()));
                self.dungeons(current, true);
            }
            StoreJob::Dungeon(id) => {
                let names = self.shared.names();
                if let Ok(Some(value)) = self.store.get_dungeon::<Value>(&id)
                    && let Some(mut run) = resolve::run_of(&names, &value)
                {
                    run.summary.status = ended(&run.summary.status).into();
                    (self.publish)(FeedEvent::Dungeon(Arc::new(run)));
                }
            }
            StoreJob::Export { dungeon, to } => {
                let result = self.store.export_history(None, dungeon.as_deref()).and_then(|archive| archive.write()).and_then(|bytes| Ok(std::fs::write(&to, bytes)?));
                (self.publish)(match result {
                    Ok(()) => FeedEvent::HistoryMessage { text: format!("Exported to {}", to.display()), error: false },
                    Err(error) => FeedEvent::HistoryMessage { text: error.to_string(), error: true },
                });
            }
            StoreJob::Import(path) => {
                let result = std::fs::read(&path)
                    .map_err(|error| error.to_string())
                    .and_then(|bytes| if bytes.is_empty() || bytes.len() > meter_store::MAX_UPLOAD_BYTES { Err("Choose a history file smaller than 40 MB.".to_owned()) } else { Ok(bytes) })
                    .and_then(|bytes| HistoryArchive::read(&bytes).and_then(|archive| self.store.import_history(&archive)).map_err(|error| error.to_string()));
                (self.publish)(match result {
                    Ok(result) => {
                        let skipped = result.skipped_encounters + result.skipped_dungeons;
                        let mut text = format!("Imported {} encounters and {} dungeons.", result.imported_encounters, result.imported_dungeons);
                        if skipped > 0 {
                            text.push_str(&format!(" {skipped} existing records or records over the storage limit were skipped."));
                        }
                        FeedEvent::HistoryMessage { text, error: false }
                    }
                    Err(text) => FeedEvent::HistoryMessage { text, error: true },
                });
                self.dungeons(vec![], true);
            }
            StoreJob::Barrier(done) => {
                let _ = done.send(());
            }
        }
    }

    fn identities(&self, identities: &Identities) -> meter_store::Result<()> {
        let equipment = |gear: &Option<core_identity::Gear>| gear.as_ref().map(|gear| gear.to_vec());
        let characters: Vec<(Uuid, meter_store::KnownCharacter)> = identities
            .characters
            .iter()
            .map(|(id, character)| (uuid(id), meter_store::KnownCharacter { name: character.name.clone(), equipment: equipment(&character.equipment), skills: character.skills.clone() }))
            .collect();
        let unidentified: Vec<meter_store::UnidentifiedPlayer> = identities
            .unidentified
            .iter()
            .map(|player| meter_store::UnidentifiedPlayer {
                member_id: player.member_id.clone(),
                record_id: player.record_id.clone(),
                object_id: player.object_id,
                equipment: equipment(&player.equipment),
                candidates: player.candidates.iter().map(uuid).collect(),
                timestamp: player.timestamp,
                skills: player.skills.clone(),
                visit: player.visit.clone(),
            })
            .collect();
        let sightings: Vec<meter_store::IdentitySighting> = identities
            .sightings
            .iter()
            .map(|sighting| meter_store::IdentitySighting { character_id: uuid(&sighting.character_id), object_id: sighting.object_id, visit: sighting.visit.clone(), timestamp: sighting.timestamp, method: sighting.method.clone() })
            .collect();
        self.store.observe_identities(characters.iter().map(|(id, character)| (id, character)), &unidentified, &sightings)?;
        if let Some(skills) = &identities.skills {
            let skills: Vec<(i32, BTreeMap<i32, i32>)> = skills.iter().map(|(skill, weapons)| (*skill, weapons.iter().map(|(weapon, count)| (*weapon, *count)).collect())).collect();
            self.store.observe_skill_weapons(skills.iter().map(|(skill, weapons)| (skill, weapons)))?;
        }
        if let Some(timeline) = &identities.timeline {
            let timeline: Vec<meter_store::IdentityTimelineEntry> = timeline
                .iter()
                .map(|entry| meter_store::IdentityTimelineEntry {
                    timestamp: entry.timestamp,
                    visit: entry.visit.clone(),
                    kind: entry.kind.clone(),
                    character_id: uuid(&entry.character_id),
                    name: entry.name.clone(),
                    object_id: entry.object_id,
                    equipment: equipment(&entry.equipment),
                })
                .collect();
            self.store.observe_timeline(&timeline)?;
        }
        Ok(())
    }

    /// `GET /api/dungeons`, published only when the list changed.
    fn dungeons(&mut self, current: Vec<meter_store::DungeonSummary>, force: bool) {
        let stored = self.store.list_dungeons().unwrap_or_default();
        let mut stored: Vec<_> = stored.into_iter().filter(|run| !current.iter().any(|active| active.id == run.id)).collect();
        for run in &mut stored {
            run.status = ended(&run.status).into();
        }
        let mut list = current;
        list.extend(stored);
        list.truncate(100);
        if !force && self.listed.as_ref() == Some(&list) {
            return;
        }
        (self.publish)(FeedEvent::Dungeons(Arc::new(list.iter().map(resolve::summary_of).collect())));
        self.listed = Some(list);
    }
}

/// A run read back from the history is never the one being recorded (the engine serves that one itself): one saved as
/// running or paused was left so by a meter that closed mid-run, and it is shown as finished instead of still running.
fn ended(status: &str) -> &str {
    if matches!(status, "running" | "paused") { "completed" } else { status }
}

/// Runs the store jobs one after another on tokio's blocking pool.
pub(crate) async fn store_loop(config: Config, shared: Arc<Shared>, publish: Publisher, store: Arc<EncounterStore>, context: Arc<CharacterContextStore>, mut jobs: tokio::sync::mpsc::UnboundedReceiver<StoreJob>) {
    let mut worker = Some(StoreWorker { config, shared, publish, store, context, listed: None });
    while let Some(job) = jobs.recv().await {
        // On a slow disk saves queue up behind one another: what is waiting is taken together, and a whole record that
        // a later save of the same record replaces is not written twice.
        let mut batch = vec![job];
        while let Ok(job) = jobs.try_recv() {
            batch.push(job);
        }
        let batch = coalesce(batch);
        let mut taken = worker.take().unwrap();
        match tokio::task::spawn_blocking(move || {
            for job in batch {
                taken.run(job);
            }
            taken
        })
        .await
        {
            Ok(back) => worker = Some(back),
            Err(_) => return,
        }
    }
}

/// What a job writes whole, so that a later job with the same key makes it pointless: an encounter or a dungeon run.
fn replaced_by(job: &StoreJob) -> Option<(u8, &str)> {
    match job {
        StoreJob::SaveEncounter(snapshot, _) => Some((0, &snapshot.id)),
        StoreJob::SaveDungeon(run) => Some((1, &run.id)),
        _ => None,
    }
}

/// Jobs that read what was saved before them (or promise it was saved): nothing is dropped across one of them.
fn reads_saves(job: &StoreJob) -> bool {
    matches!(job, StoreJob::Barrier(_) | StoreJob::Export { .. } | StoreJob::Import(_) | StoreJob::Dungeons(_) | StoreJob::Dungeon(_))
}

/// Drops each whole-record save followed by another save of the same record before any job that reads the saves.
/// An encounter saved even when empty is kept unless the later save is too.
fn coalesce(batch: Vec<StoreJob>) -> Vec<StoreJob> {
    if batch.len() < 2 {
        return batch;
    }
    let mut keep = vec![true; batch.len()];
    for index in 0..batch.len() {
        let Some(key) = replaced_by(&batch[index]) else { continue };
        let empty_too = |job: &StoreJob| matches!(job, StoreJob::SaveEncounter(_, true));
        for later in &batch[index + 1..] {
            if reads_saves(later) {
                break;
            }
            if replaced_by(later) == Some(key) && (!empty_too(&batch[index]) || empty_too(later)) {
                keep[index] = false;
                break;
            }
        }
    }
    batch.into_iter().zip(keep).filter_map(|(job, keep)| keep.then_some(job)).collect()
}

/// What the AlbionLab publish loop reads from the engine.
pub(crate) struct Context(pub Arc<Shared>);

impl LabContext for Context {
    fn record(&self) -> Arc<CombatSnapshot> {
        self.0.lab_view().record
    }
    fn dungeons(&self) -> Vec<Arc<DungeonRunSnapshot>> {
        self.0.lab_view().dungeons.to_vec()
    }
    fn character(&self) -> Option<(String, Option<String>)> {
        self.0.lab_view().character
    }
    fn item_id(&self, index: i32) -> Option<String> {
        self.0.sources().find_item(index).map(|item| item.id.clone())
    }
    fn item_id_by_name(&self, name: &str) -> Option<String> {
        self.0.sources().item_id_by_name(name)
    }
    fn weapon_family(&self, index: i32) -> Option<String> {
        self.0.maps().weapon_family(Some(index))
    }
}

pub(crate) fn lab_status(status: &meter_lab::LabStatus, avatar: Option<Vec<u8>>) -> feed::LabStatus {
    feed::LabStatus {
        server: status.server.as_str().into(),
        connected: status.connected,
        account: status.account.as_ref().map(|account| (account.name.clone(), avatar)),
        pairing: status.pairing.as_ref().map(|pairing| (pairing.code.clone(), pairing.verify_url.clone())),
        pairing_error: status.pairing_error.as_deref().map(Into::into),
        session: status.session.as_ref().map(|session| feed::LabSession {
            id: session.id.as_str().into(),
            url: session.url.as_str().into(),
            visibility: session.visibility.as_str().into(),
            anonymize: session.anonymize,
            state: session.state.as_str().into(),
            error: session.error.clone(),
            title: session.title.clone(),
        }),
        share_location: status.share_location,
        visibility: status.visibility.as_str().into(),
        anonymize: status.anonymize,
        suggested_title: status.suggested_title.clone(),
    }
}

/// The account picture for the AlbionLab card, at most 256 KB.
async fn avatar(http: &reqwest::Client, url: &str) -> Option<Vec<u8>> {
    let mut response = http.get(url).send().await.ok()?.error_for_status().ok()?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() + chunk.len() > 256_000 {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    Some(bytes)
}

/// Publishes the AlbionLab card whenever it changes and tells the engine whether anyone reads the live record.
pub(crate) async fn lab_status_loop(lab: AlbionLabService, shared: Arc<Shared>, publish: Publisher, cancel: meter_lab::CancellationToken) {
    let http = reqwest::Client::builder().timeout(Duration::from_secs(8)).build().expect("HTTP client");
    let mut last: Option<meter_lab::LabStatus> = None;
    let mut avatars: (String, Option<Vec<u8>>) = (String::new(), None);
    let mut timer = tokio::time::interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            _ = timer.tick() => {}
            _ = shared.lab_changed.notified() => {}
            _ = cancel.cancelled() => return,
        }
        let status = lab.status();
        shared.lab_active.store(status.connected, Ordering::Relaxed);
        if last.as_ref() == Some(&status) {
            continue;
        }
        if let Some(account) = &status.account
            && !account.avatar_url.is_empty()
            && avatars.0 != account.avatar_url
        {
            avatars = (account.avatar_url.clone(), avatar(&http, &account.avatar_url).await);
        }
        publish(FeedEvent::Lab(Arc::new(lab_status(&status, status.account.as_ref().and(avatars.1.clone())))));
        last = Some(status);
    }
}

pub(crate) fn device_list(config: &Config, shared: &Shared) -> feed::DeviceList {
    let list = config.capture.device_list();
    let selected = shared.selected_device.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
    feed::DeviceList {
        library: list.library,
        debug_enabled: config.debug,
        selected_device: selected.or(list.selected_device).map(Into::into),
        methods: list.methods.iter().map(|method| feed::CaptureMethod { id: method.id.into(), name: method.name.into(), available: method.available }).collect(),
        devices: list.devices.iter().map(|device| feed::CaptureDevice { name: device.name.as_str().into(), description: device.description.as_str().into(), method: device.method.into(), flags: device.flags }).collect(),
        error: list.error,
    }
}

pub(crate) fn catalog(maps: &MapCatalog) -> Option<feed::Catalog> {
    let data = maps.data()?;
    let tier = |tier: Option<i32>| tier.and_then(|tier| u8::try_from(tier).ok());
    Some(feed::Catalog {
        game_version: Some(data.game_version.clone()),
        imported_at: Some(data.imported_at.clone()),
        weapons: data.weapons.iter().flatten().map(|weapon| feed::CatalogEntry { id: weapon.id.as_str().into(), name: weapon.name.as_str().into(), group: weapon.family.as_str().into(), tier: tier(weapon.tier) }).collect(),
        maps: data.maps.iter().map(|map| feed::CatalogEntry { id: map.id.as_str().into(), name: map.name.as_str().into(), group: map.kind.as_str().into(), tier: tier(map.tier) }).collect(),
        mobs: data.mobs.iter().flatten().map(mob_entry).collect(),
        item_names_pt: Arc::new(data.item_names_pt.clone().unwrap_or_default()),
    })
}

pub(crate) fn mob_entry(mob: &meter_core::maps::MobDefinition) -> feed::MobEntry {
    feed::MobEntry {
        index: mob.index,
        id: mob.id.as_str().into(),
        name: mob.name.as_str().into(),
        name_pt: mob.name_pt.as_deref().map(Into::into),
        tier: mob.tier.and_then(|tier| u8::try_from(tier).ok()),
        category: mob.category.as_str().into(),
        faction: mob.faction.as_str().into(),
    }
}

const IMPORT_FAILED: &str = "The game files could not be imported. Select an installed game folder with valid world.bin, items.bin and localization.bin files.";

/// The browser's folder walk of Library.tsx: `…/GameData/cluster/world.bin`, `items.bin` and `localization.bin` next
/// to `cluster`, and `version.txt` at the game root above `Albion-Online_Data`.
fn game_files(folder: &Path) -> Result<(PathBuf, PathBuf), String> {
    fn find(directory: &Path, depth: usize, found: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(directory) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() && depth > 0 {
                find(&path, depth - 1, found);
            } else if path.ends_with("GameData/cluster/world.bin") {
                found.push(path);
            }
        }
    }
    let mut found = vec![];
    find(folder, 8, &mut found);
    let [world] = found.as_slice() else { return Err("Select one installed game folder containing GameData/cluster/world.bin.".into()) };
    let game_data = world.parent().and_then(Path::parent).ok_or(IMPORT_FAILED)?.to_path_buf();
    Ok((world.clone(), game_data))
}

fn read_limited(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::metadata(path) {
        Err(_) => Ok(None),
        Ok(metadata) if metadata.len() == 0 || metadata.len() > 20_000_000 => Err(IMPORT_FAILED.into()),
        Ok(_) => std::fs::read(path).map(Some).map_err(|_| IMPORT_FAILED.to_owned()),
    }
}

/// The game's version from `version.txt` at the game root above `Albion-Online_Data`
/// ("albiononline-linux-full-1.32.050.348616"); "unknown" when the file is not there.
fn game_version(game_data: &Path) -> Result<String, String> {
    let root = game_data.ancestors().find(|path| path.file_name().is_some_and(|name| name == "Albion-Online_Data")).and_then(Path::parent).unwrap_or(game_data);
    let version = std::fs::metadata(root.join("version.txt"))
        .ok()
        .filter(|metadata| metadata.len() < 1000)
        .and_then(|_| std::fs::read_to_string(root.join("version.txt")).ok())
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "unknown".into());
    if version.chars().count() > 200 {
        return Err(IMPORT_FAILED.into());
    }
    Ok(version)
}

/// The patch in a version string: "albiononline-linux-full-1.32.050.348616" → "1.32.050.348616". The platform word
/// differs between the shipped (Linux-built) catalog and a Windows installation of the same patch.
fn patch(version: &str) -> &str {
    version.rsplit('-').next().unwrap_or(version)
}

/// Whether the installed game's catalogs should replace the active ones: a different patch, and a version actually
/// read (an installation without version.txt cannot be compared, and is left to the manual import).
pub(crate) fn needs_import(installed: &str, active: &str) -> bool {
    installed != "unknown" && patch(installed) != patch(active)
}

/// `game-settings.json`: the GameData folder of the last successful import, looked at first at startup.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GameSettings {
    #[serde(default)]
    pub game_data: Option<PathBuf>,
}

const GAME_SETTINGS_FILE: &str = "game-settings.json";

impl GameSettings {
    pub fn load(storage: &Path) -> Self {
        std::fs::read_to_string(storage.join(GAME_SETTINGS_FILE)).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
    }

    pub fn save(&self, storage: &Path) -> std::io::Result<()> {
        meter_store::paths::write_atomic(&storage.join(GAME_SETTINGS_FILE), &serde_json::to_vec(self)?)
    }
}

/// `…/Albion-Online_Data/StreamingAssets/GameData` under an installation root, which holds the game in `game_x64`
/// (the launcher, Steam), `game` (32-bit) or directly.
fn game_data_in(root: &Path) -> Option<PathBuf> {
    ["game_x64", "game", "."].iter().map(|layout| root.join(layout).join("Albion-Online_Data").join("StreamingAssets").join("GameData")).find(|game_data| game_data.join("cluster").join("world.bin").is_file())
}

/// Where the launcher and Steam install the game by default, on this platform.
fn default_install_roots() -> Vec<PathBuf> {
    let variable = |name: &str| std::env::var_os(name).map(PathBuf::from).filter(|path| path.is_absolute());
    let mut roots = Vec::new();
    if cfg!(windows) {
        for programs in [variable("ProgramFiles(x86)"), variable("ProgramFiles"), variable("LOCALAPPDATA")].into_iter().flatten() {
            roots.push(programs.join("AlbionOnline"));
            roots.push(programs.join("Albion Online"));
            roots.push(programs.join("Steam").join("steamapps").join("common").join("Albion Online"));
        }
    } else {
        roots.push(PathBuf::from("/opt/albion-online-launcher-bin/game_x64"));
        roots.push(PathBuf::from("/opt/albion-online-launcher-bin"));
        if let Some(home) = variable("HOME") {
            for steam in [home.join(".local/share/Steam"), home.join(".steam/steam"), home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam")] {
                roots.push(steam.join("steamapps").join("common").join("Albion Online"));
            }
        }
    }
    roots
}

/// The installed game's GameData folder: the one the last import read when it is still there, else the first default
/// installation found.
fn installed_game_data(storage: &Path) -> Option<PathBuf> {
    let remembered = GameSettings::load(storage).game_data.filter(|game_data| game_data.join("cluster").join("world.bin").is_file());
    remembered.or_else(|| default_install_roots().iter().find_map(|root| game_data_in(root)))
}

/// What an import of a game folder read: the maps (with mobs and item names) and, when its spell and item files were
/// readable, the combat catalog.
pub(crate) struct Imported {
    pub maps: MapCatalogData,
    pub sources: Option<CombatSourceData>,
    pub game_data: PathBuf,
}

/// Reads items.bin, spells.bin (and localization.bin, transformations.bin) into the combat catalog and writes it to
/// `<storage>/assets/combat.json`, where `Config::load_sources` prefers it to the shipped one from the next start.
fn import_sources(config: &Config, game_data: &Path, localization: Option<&[u8]>, version: &str) -> Result<CombatSourceData, String> {
    let items = read_limited(&game_data.join("items.bin"))?.ok_or(IMPORT_FAILED)?;
    let spells = read_limited(&game_data.join("spells.bin"))?.ok_or(IMPORT_FAILED)?;
    let transformations = read_limited(&game_data.join("transformations.bin"))?;
    let data = meter_core::importer::import_combat(&items, &spells, localization, version, transformations.as_deref()).map_err(|error| error.to_string())?;
    meter_store::paths::write_atomic(&config.combat_path(), &serde_json::to_vec(&data).map_err(|error| error.to_string())?).map_err(|error| error.to_string())?;
    Ok(data)
}

pub(crate) fn import_catalog(config: &Config, folder: &Path) -> Result<Imported, String> {
    let (world, game_data) = game_files(folder)?;
    let world = read_limited(&world)?.ok_or(IMPORT_FAILED)?;
    let items = read_limited(&game_data.join("items.bin"))?;
    let localization = read_limited(&game_data.join("localization.bin"))?;
    let version = game_version(&game_data)?;
    let mut data = meter_core::importer::import_maps(&world, items.as_deref(), localization.as_deref(), &version, "browser-folder-selection/world.bin").map_err(|_| IMPORT_FAILED.to_owned())?;
    // The installed game's mobs, matching its patch; a folder without a readable mobs.bin keeps the shipped ones.
    data.mobs = read_limited(&game_data.join("mobs.bin"))
        .ok()
        .flatten()
        .and_then(|mobs| meter_core::importer::import_mobs(&mobs, localization.as_deref()).ok())
        .or_else(|| config.shipped_mobs());
    if data.item_names_pt.is_none() {
        data.item_names_pt = config.shipped_item_names();
    }
    let mut catalog = MapCatalog::default();
    catalog.save(config.maps_path(), data.clone()).map_err(|error| error.to_string())?;
    // The maps are the import the user asked for; a folder whose spells cannot be read keeps the combat catalog it had.
    let sources = import_sources(config, &game_data, localization.as_deref(), &version)
        .inspect_err(|error| eprintln!("game data: the combat catalog was not imported from {}: {error}", game_data.display()))
        .ok();
    Ok(Imported { maps: data, sources, game_data })
}

/// The services the router hands commands to.
#[derive(Clone)]
pub(crate) struct Services {
    pub config: Config,
    pub shared: Arc<Shared>,
    pub publish: Publisher,
    pub engine: crossbeam_channel::Sender<Input>,
    pub lab: AlbionLabService,
    pub icons: Arc<WeaponIconCache>,
    pub importing: Arc<AtomicBool>,
}

impl Services {
    pub fn devices(&self, runtime: &tokio::runtime::Handle) {
        let this = self.clone();
        runtime.spawn_blocking(move || (this.publish)(FeedEvent::Devices(Arc::new(device_list(&this.config, &this.shared)))));
    }

    pub fn import_catalog(&self, runtime: &tokio::runtime::Handle, folder: PathBuf) {
        if self.importing.swap(true, Ordering::AcqRel) {
            return (self.publish)(FeedEvent::CatalogMessage("Another import is running.".into()));
        }
        let this = self.clone();
        runtime.spawn_blocking(move || {
            match import_catalog(&this.config, &folder) {
                Ok(imported) => {
                    let (maps, weapons) = (imported.maps.map_count, imported.maps.weapon_count);
                    this.apply(imported);
                    (this.publish)(FeedEvent::CatalogMessage(format!("imported:{maps}:{weapons}")));
                }
                Err(message) => (this.publish)(FeedEvent::CatalogMessage(message)),
            }
            this.importing.store(false, Ordering::Release);
        });
    }

    /// Puts imported catalogs to use: the shared copies for the services, the engine's at its next input, the UI's
    /// lists; and remembers the folder for the next start's check.
    fn apply(&self, imported: Imported) {
        let maps = Arc::new(MapCatalog::new(Some(imported.maps)));
        self.shared.set_maps(maps.clone());
        let _ = self.engine.send(Input::Catalog(maps.clone()));
        if let Some(catalog) = catalog(&maps) {
            (self.publish)(FeedEvent::Catalog(Arc::new(catalog)));
        }
        if let Some(data) = imported.sources {
            let sources = Arc::new(CombatSourceCatalog::new(data));
            self.shared.set_sources(sources.clone());
            let _ = self.engine.send(Input::Sources(sources.clone()));
            (self.publish)(FeedEvent::Sources(sources));
        }
        if let Err(error) = (GameSettings { game_data: Some(imported.game_data) }).save(&self.config.storage) {
            eprintln!("game data: the game folder was not remembered: {error}");
        }
    }

    /// At startup: when the installed game (the folder last imported, else a default installation) is another patch
    /// than the active combat catalog, its catalogs are imported and applied as a manual import would, without asking.
    /// Nothing found, or anything failing, leaves the current catalogs in place.
    pub fn refresh_game_data(&self, runtime: &tokio::runtime::Handle) {
        let this = self.clone();
        runtime.spawn_blocking(move || {
            let Some(game_data) = installed_game_data(&this.config.storage) else { return };
            let installed = match game_version(&game_data) {
                Ok(version) => version,
                Err(error) => return eprintln!("game data: the version of {} was not read: {error}", game_data.display()),
            };
            if !needs_import(&installed, this.shared.sources().version()) {
                return;
            }
            if this.importing.swap(true, Ordering::AcqRel) {
                return;
            }
            eprintln!("game data: importing {installed} from {} (the catalog is {})", game_data.display(), this.shared.sources().version());
            match import_catalog(&this.config, &game_data) {
                Ok(imported) => this.apply(imported),
                Err(error) => eprintln!("game data: the import failed: {error}"),
            }
            this.importing.store(false, Ordering::Release);
        });
    }

    pub fn icon(&self, runtime: &tokio::runtime::Handle, id: Arc<str>) {
        let this = self.clone();
        runtime.spawn(async move {
            if this.icons.get(&id).await.is_some() {
                let path = meter_store::paths::weapon_icons_directory(&this.config.storage).join(format!("{id}.png"));
                (this.publish)(FeedEvent::Icon(id, path));
            }
        });
    }

    /// The AlbionLab commands, with the C# endpoint checks and error texts.
    pub fn lab(&self, runtime: &tokio::runtime::Handle, command: feed::Command) {
        let this = self.clone();
        runtime.spawn(async move {
            let unreachable = |error: meter_lab::LabError| FeedEvent::LabError(format!("AlbionLab is unreachable: {error}"));
            let event = match command {
                feed::Command::LabConnect => this.lab.connect().await.err().map(unreachable),
                feed::Command::LabDisconnect => {
                    this.lab.disconnect().await;
                    None
                }
                feed::Command::LabShareLocation(share) => {
                    this.lab.share_location(share);
                    None
                }
                feed::Command::LabTitle(title) if title.encode_utf16().count() > 80 => Some(FeedEvent::LabError("The name is limited to 80 characters.".into())),
                feed::Command::LabTitle(title) => this.lab.update_session(Some(&title), None, None).await.err().map(unreachable),
                feed::Command::LabVisibility(visibility) if !matches!(visibility.as_str(), "private" | "unlisted" | "public") => Some(FeedEvent::LabError("Unknown visibility.".into())),
                feed::Command::LabVisibility(visibility) => this.lab.update_session(None, Some(&visibility), None).await.err().map(unreachable),
                feed::Command::LabAnonymize(anonymize) => this.lab.update_session(None, None, Some(anonymize)).await.err().map(unreachable),
                _ => None,
            };
            if let Some(event) = event {
                (this.publish)(event);
            }
            this.shared.lab_changed.notify_one();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::{GameSettings, Path, default_install_roots, game_data_in, installed_game_data, needs_import};

    #[test]
    fn the_installed_game_is_imported_when_its_patch_differs_from_the_active_catalogs() {
        assert!(needs_import("albiononline-linux-full-1.32.050.348616", "albiononline-linux-full-1.32.030.347801"));
        assert!(needs_import("albiononline-linux-full-1.32.050.348616", "unknown"));
        assert!(!needs_import("albiononline-linux-full-1.32.050.348616", "albiononline-linux-full-1.32.050.348616"));
        // The same patch on Windows against the Linux-built shipped catalog: nothing to import.
        assert!(!needs_import("albiononline-windows-full-1.32.050.348616", "albiononline-linux-full-1.32.050.348616"));
        // No version.txt: nothing to compare with, the manual import stays the way.
        assert!(!needs_import("unknown", "albiononline-linux-full-1.32.050.348616"));
        assert!(!needs_import("unknown", "unknown"));
    }

    #[test]
    fn game_data_is_found_under_the_launcher_steam_and_flat_layouts_and_the_remembered_folder_first() {
        let directory = std::env::temp_dir().join(format!("meter-game-data-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        let world = |root: &Path, layout: &str| {
            let game_data = root.join(layout).join("Albion-Online_Data").join("StreamingAssets").join("GameData");
            std::fs::create_dir_all(game_data.join("cluster")).unwrap();
            std::fs::write(game_data.join("cluster").join("world.bin"), b"x").unwrap();
            game_data
        };
        assert_eq!(game_data_in(&directory.join("none")), None);
        let launcher = world(&directory.join("launcher"), "game_x64");
        let steam = world(&directory.join("steam"), "game");
        let flat = world(&directory.join("flat"), ".");
        assert_eq!(game_data_in(&directory.join("launcher")), Some(launcher.clone()));
        assert_eq!(game_data_in(&directory.join("steam")), Some(steam));
        assert_eq!(game_data_in(&directory.join("flat")), Some(flat));
        let storage = directory.join("storage");
        GameSettings { game_data: Some(launcher.clone()) }.save(&storage).unwrap();
        assert_eq!(GameSettings::load(&storage).game_data, Some(launcher.clone()));
        assert_eq!(installed_game_data(&storage), Some(launcher));
        // A remembered folder that is gone (the game was uninstalled or moved) is not an installation.
        GameSettings { game_data: Some(directory.join("gone")) }.save(&storage).unwrap();
        assert_eq!(installed_game_data(&storage), default_install_roots().iter().find_map(|root| game_data_in(root)));
        assert_eq!(GameSettings::load(&directory.join("nowhere")), GameSettings::default());
    }

    #[test]
    fn a_run_read_back_from_the_history_is_never_shown_running() {
        assert_eq!(super::ended("running"), "completed");
        assert_eq!(super::ended("paused"), "completed");
        assert_eq!(super::ended("completed"), "completed");
    }

    use super::*;

    fn record(id: &str, empty_too: bool) -> StoreJob {
        let mut snapshot = meter_core::CombatEngine::empty(None).snapshot(true, "completed");
        snapshot.id = id.into();
        StoreJob::SaveEncounter(Box::new(snapshot), empty_too)
    }

    fn saved(batch: &[StoreJob]) -> Vec<String> {
        batch
            .iter()
            .map(|job| match job {
                StoreJob::SaveEncounter(snapshot, empty_too) => format!("{}{}", snapshot.id, if *empty_too { "!" } else { "" }),
                StoreJob::Barrier(_) => "|".into(),
                _ => "?".into(),
            })
            .collect()
    }

    #[test]
    fn a_record_saved_again_before_anything_reads_it_is_written_once() {
        let (barrier, _) = tokio::sync::oneshot::channel();
        let batch = vec![record("a", false), record("b", false), record("a", false), StoreJob::Barrier(barrier), record("a", false)];
        assert_eq!(saved(&coalesce(batch)), ["b", "a", "|", "a"]);
    }

    #[test]
    fn a_save_kept_even_when_empty_is_not_replaced_by_one_that_is_not() {
        assert_eq!(saved(&coalesce(vec![record("a", true), record("a", false)])), ["a!", "a"]);
        assert_eq!(saved(&coalesce(vec![record("a", false), record("a", true)])), ["a!"]);
    }
}

