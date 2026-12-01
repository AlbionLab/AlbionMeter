//! The combat catalog follows the installed game: the "Game data" import reads it next to the maps, the imported
//! copy is preferred to the shipped one, and at startup a game of another patch is imported without being asked.

mod common;

use common::*;
use meter_core::testkit::game_file;
use meter_runtime::feed::FeedEvent;
use meter_runtime::Command;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const INSTALLED: &str = "albiononline-linux-full-1.32.050.348616";

/// A made-up installation: `<root>/game_x64/Albion-Online_Data/StreamingAssets/GameData` with the files the import
/// reads and a `version.txt` at the game root.
fn install_game(root: &Path, version: &str) -> PathBuf {
    let game = root.join("game_x64");
    let game_data = game.join("Albion-Online_Data").join("StreamingAssets").join("GameData");
    std::fs::create_dir_all(game_data.join("cluster")).unwrap();
    std::fs::write(game.join("version.txt"), format!("{version}\n")).unwrap();
    std::fs::write(game_data.join("cluster").join("world.bin"), game_file("<world><clusters><cluster id='1315' displayname='Hall' type='DUNGEON' file='Dungeon_T5_Hall.cluster.xml'/></clusters></world>")).unwrap();
    std::fs::write(
        game_data.join("items.bin"),
        game_file(concat!(
            "<items><weapon uniquename='T4_MAIN_HOLYSTAFF' slottype='mainhand' tier='4' shopcategory='weapons' shopsubcategory1='holystaff'>",
            "<craftingspelllist><craftspell uniquename='HOLY_FLASH'/></craftingspelllist></weapon></items>"
        )),
    )
    .unwrap();
    std::fs::write(game_data.join("spells.bin"), game_file("<spells><activespell uniquename='ARENA_ENTER' neutraleffect='true'/><activespell uniquename='HOLY_FLASH'/></spells>")).unwrap();
    game_data
}

/// Shipped assets whose combat.json is of `version`, with no items or spells.
fn shipped_assets(directory: &Path, version: &str) -> PathBuf {
    let assets = directory.join("shipped");
    std::fs::create_dir_all(&assets).unwrap();
    std::fs::write(assets.join("combat.json"), format!(r#"{{"version":"{version}","items":[],"spells":[]}}"#)).unwrap();
    assets
}

fn sources_after(events: &Events, from: usize) -> Arc<meter_core::CombatSourceCatalog> {
    events.wait_from(from, Duration::from_secs(20), |event| match event {
        FeedEvent::Sources(sources) => Some(sources.clone()),
        _ => None,
    })
}

fn sources_published(events: &Events) -> Vec<String> {
    events.all().iter().filter_map(|event| if let FeedEvent::Sources(sources) = event { Some(sources.version().to_owned()) } else { None }).collect()
}

#[test]
fn the_game_folder_import_reads_the_combat_catalog_too_and_the_next_start_prefers_it_to_the_shipped_one() {
    let directory = temp_dir("catalog-import");
    let game_data = install_game(&directory.join("AlbionOnline"), INSTALLED);
    let storage = directory.join("storage");
    let make_config = |capture: Arc<FakeCapture>| {
        let (_, time) = ManualClock::new(1_000_000);
        let mut config = config(&storage, capture, time);
        config.assets = Some(shipped_assets(&directory, "albiononline-linux-full-1.32.030.347801"));
        config
    };
    let capture = Arc::new(FakeCapture::default());
    let source = capture.source();
    let mut meter = Meter::start(make_config(capture));
    assert_eq!(sources_after(&meter.events, 0).version(), "albiononline-linux-full-1.32.030.347801");
    // A record under way when the import lands keeps counting.
    let mut game = Game::default();
    meter.start_capture();
    assert_eq!(meter.record(Command::StartRecord), None);
    send(&source, game.join(1_100_000));
    send(&source, game.hit(-100.0, 1_200_000));
    meter.wait_frames(2);
    let from = meter.events.len();
    meter.handle().send(Command::ImportCatalog(directory.join("AlbionOnline")));
    let imported = sources_after(&meter.events, from);
    assert_eq!(imported.version(), INSTALLED);
    assert_eq!(imported.find_item(1).map(|item| item.id.as_str()), Some("T4_MAIN_HOLYSTAFF"));
    assert!(imported.is_game_effect(0) && !imported.is_game_effect(1));
    let message = meter.events.wait_from(from, Duration::from_secs(20), |event| match event {
        FeedEvent::CatalogMessage(text) => Some(text.clone()),
        _ => None,
    });
    assert_eq!(message, "imported:1:1");
    send(&source, game.hit(-50.0, 1_300_000));
    meter.wait_frames(3);
    meter.settle();
    assert_eq!(meter.events.last_snapshot().total_damage, 150.0);
    meter.shutdown();
    let written: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(storage.join("assets").join("combat.json")).unwrap()).unwrap();
    assert_eq!(written["version"], INSTALLED);
    let settings: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(storage.join("game-settings.json")).unwrap()).unwrap();
    assert_eq!(settings["gameData"], game_data.to_string_lossy().as_ref());

    // The next start reads the imported catalog, not the shipped one.
    let mut meter = Meter::start(make_config(Arc::new(FakeCapture::default())));
    assert_eq!(sources_after(&meter.events, 0).version(), INSTALLED);
    meter.shutdown();
}

#[test]
fn at_startup_an_installed_game_of_another_patch_is_imported_by_itself_and_the_same_patch_is_left_alone() {
    let directory = temp_dir("catalog-refresh");
    let game_data = install_game(&directory.join("AlbionOnline"), INSTALLED);
    let storage = directory.join("storage");
    std::fs::create_dir_all(&storage).unwrap();
    std::fs::write(storage.join("game-settings.json"), format!(r#"{{"gameData":{}}}"#, serde_json::to_string(&game_data).unwrap())).unwrap();
    let make_config = |shipped: &str| {
        let (_, time) = ManualClock::new(1_000_000);
        let mut config = config(&storage, Arc::new(FakeCapture::default()), time);
        config.assets = Some(shipped_assets(&directory, shipped));
        config.refresh_game_data = true;
        config
    };
    // The same patch, as a Windows installation names it against the Linux-built shipped catalog: nothing happens.
    let mut meter = Meter::start(make_config("albiononline-windows-full-1.32.050.348616"));
    meter.settle();
    meter.settle();
    assert_eq!(sources_published(&meter.events), ["albiononline-windows-full-1.32.050.348616"]);
    assert!(!storage.join("assets").join("combat.json").exists());
    meter.shutdown();

    // An older shipped catalog: the installed game's is imported in the background and applied.
    let mut meter = Meter::start(make_config("albiononline-linux-full-1.32.030.347801"));
    let imported = meter.events.wait_from(0, Duration::from_secs(20), |event| match event {
        FeedEvent::Sources(sources) if sources.version() == INSTALLED => Some(sources.clone()),
        _ => None,
    });
    assert!(imported.is_game_effect(0) && !imported.is_game_effect(1));
    assert_eq!(sources_published(&meter.events), ["albiononline-linux-full-1.32.030.347801", INSTALLED]);
    meter.events.wait_from(0, Duration::from_secs(20), |event| matches!(event, FeedEvent::Catalog(catalog) if catalog.game_version.as_deref() == Some(INSTALLED)).then_some(()));
    meter.shutdown();
    assert!(storage.join("assets").join("combat.json").exists());

    // Started again, the imported catalog is the active one and matches the game: no import this time.
    let mut meter = Meter::start(make_config("albiononline-linux-full-1.32.030.347801"));
    meter.settle();
    meter.settle();
    assert_eq!(sources_published(&meter.events), [INSTALLED]);
    meter.shutdown();
}
