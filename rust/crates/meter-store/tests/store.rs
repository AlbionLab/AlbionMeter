use meter_store::{json, local_capture_files, CaptureSettings, CharacterContextStore, EncounterStore, LISTED_ENCOUNTERS, RETAINED_ENCOUNTERS};
use serde_json::{json, Value};
use std::collections::HashMap;

mod common;
use common::{snapshot, TempDir};

#[test]
fn an_explicitly_archived_empty_record_is_saved_and_automatic_empty_ones_are_not() {
    let directory = TempDir::new("empty");
    let store = EncounterStore::open(directory.path(), false).unwrap();
    let empty = snapshot("empty", "2026-11-01T10:00:00.5+00:00", 0.0);
    store.save(&empty, false).unwrap();
    assert!(store.list().unwrap().is_empty());
    store.save(&empty, true).unwrap();
    assert_eq!(store.list().unwrap()[0].id, "empty");
    let saved: Value = serde_json::from_str(&store.get("empty").unwrap().unwrap()).unwrap();
    assert_eq!(saved["status"], "completed");
    assert!(store.get("' OR 1=1 --").unwrap().is_none());
    let started: String = rusqlite::Connection::open(store.database_path()).unwrap().query_row("SELECT started_at FROM encounters", [], |row| row.get(0)).unwrap();
    assert_eq!(started, "2026-11-01T10:00:00.5000000+00:00");
}

#[test]
fn history_persists_across_instances_and_retention_drops_empty_records_first() {
    let directory = TempDir::new("retention");
    let store = EncounterStore::open(directory.path(), false).unwrap();
    for index in 0..20 {
        store.save(&snapshot(&format!("empty-{index}"), &format!("2026-01-01T00:00:{index:02}+00:00"), 0.0), true).unwrap();
    }
    for index in 0..RETAINED_ENCOUNTERS {
        store.save(&snapshot(&format!("fight-{index}"), &format!("2026-02-01T{:02}:{:02}:00+00:00", index / 60, index % 60), 1.0), false).unwrap();
    }
    assert!((0..20).all(|index| store.get(&format!("empty-{index}")).unwrap().is_none()));
    let reopened = EncounterStore::open(directory.path(), false).unwrap();
    assert_eq!(reopened.list().unwrap().len(), LISTED_ENCOUNTERS);
    assert_eq!(reopened.list().unwrap()[0].id, format!("fight-{}", RETAINED_ENCOUNTERS - 1));

    let mut run = json!({"id": "run", "startedAt": "2026-03-01T00:00:00+00:00", "name": "Random dungeon", "entranceMapId": "1316",
        "entranceMapName": "Hightree Lake", "mode": "live", "status": "running", "floors": [], "totals": snapshot("totals", "2026-03-01T00:00:00+00:00", 0.0)});
    reopened.save_dungeon(&run, false).unwrap();
    assert!(reopened.list_dungeons().unwrap().is_empty());
    run["totals"] = snapshot("totals", "2026-03-01T00:00:00+00:00", 5.0);
    reopened.save_dungeon(&run, false).unwrap();
    let summary = &reopened.list_dungeons().unwrap()[0];
    assert_eq!((summary.damage, summary.floors, summary.name.as_str()), (5.0, 0, "Random dungeon"));
    assert_eq!(json::to_string(&reopened.get_dungeon::<Value>("run").unwrap().unwrap()).unwrap(), json::to_string(&run).unwrap());
}

#[test]
fn skill_weapons_round_trip_in_key_order() {
    let directory = TempDir::new("skills");
    let store = EncounterStore::open(directory.path(), false).unwrap();
    let skills = std::collections::HashMap::from([(2679, std::collections::BTreeMap::from([(9618, 1), (9617, 2)]))]);
    store.observe_skill_weapons(&skills).unwrap();
    let json: String = rusqlite::Connection::open(store.database_path()).unwrap().query_row("SELECT weapons FROM skill_weapons", [], |row| row.get(0)).unwrap();
    assert_eq!(json, r#"{"9617":2,"9618":1}"#);
    assert_eq!(store.known_skill_weapons().unwrap()[&2679][&9617], 2);
}

#[test]
fn character_context_files_round_trip() {
    let directory = TempDir::new("context");
    let character = json!({"characterId": "9c0b222a-86fa-443e-a9e7-c76e167c39b1", "objectId": null, "name": "KPey", "guild": null, "alliance": "",
        "mapId": "@ISLAND@15cf", "destinationMapId": null, "locationState": "last-observed", "observedAtMicroseconds": 10, "connection": "server:0:1"});
    let party = json!({"members": [{"id": "a1736e32-cfb4-4c2d-9d41-7ef907f9191d", "name": "Trochowskyy"}], "observedAtMicroseconds": 5, "complete": true, "source": "capture", "listedAtMicroseconds": null, "partyId": null});
    {
        let store = CharacterContextStore::open(directory.path());
        assert!(store.snapshot().is_none());
        store.observe(&character);
        store.observe_party(&party);
        let mut older = party.clone();
        older["observedAtMicroseconds"] = 5.into();
        older["members"] = json!([]);
        store.observe_party(&older);
        store.observe_players(&character, &[json!({"connection": "server:0:1", "objectId": 505, "id": "9c0b222a-86fa-443e-a9e7-c76e167c39b1", "name": "KPey", "weapon": 0, "equipment": [0, null]})]);
        assert!(store.storage_error().is_none());
    }
    let captures = directory.path().join("captures");
    assert_eq!(std::fs::read_to_string(captures.join("local-character.json")).unwrap(), json::to_string(&character).unwrap());
    let reopened = CharacterContextStore::open(directory.path());
    assert_eq!(reopened.snapshot().unwrap(), character);
    assert_eq!(reopened.party().unwrap(), party);
    assert_eq!(reopened.recent_players(&character).len(), 1);
    let mut elsewhere = character.clone();
    elsewhere["mapId"] = "1301".into();
    assert!(reopened.recent_players(&elsewhere).is_empty());

    // Another character drops the saved party.
    let mut other = character.clone();
    other["characterId"] = "c1b88e43-9a80-4329-9641-fa43b34d3909".into();
    other["observedAtMicroseconds"] = 20.into();
    reopened.observe(&other);
    assert!(reopened.party().is_none() && !captures.join("local-party.json").exists());

    std::fs::write(captures.join("local-character.json"), r#"{"characterId":"00000000-0000-0000-0000-000000000000","name":"x"}"#).unwrap();
    assert!(CharacterContextStore::open(directory.path()).snapshot().is_none());
}

#[test]
fn capture_settings_and_recordings() {
    let directory = TempDir::new("capture");
    assert_eq!(CaptureSettings::load(directory.path()).device, None);
    CaptureSettings { device: Some("raw:any".into()) }.save(directory.path()).unwrap();
    assert_eq!(std::fs::read_to_string(directory.path().join("capture-settings.json")).unwrap(), "{\n  \"device\": \"raw:any\"\n}");
    assert_eq!(CaptureSettings::load(directory.path()).device.as_deref(), Some("raw:any"));

    let captures = directory.path().join("captures");
    std::fs::create_dir_all(&captures).unwrap();
    for (name, source) in [("a", "live-capture"), ("b", "replay"), ("c", "live-capture")] {
        std::fs::write(captures.join(format!("{name}.pcap")), [0u8; 24]).unwrap();
        std::fs::write(captures.join(format!("{name}.pcap.json")), json::to_string(&json!({"session": {"source": source}})).unwrap()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    std::fs::write(captures.join("d.pcap"), [0u8; 24]).unwrap();
    let files: Vec<String> = local_capture_files(&captures).iter().map(|path| path.file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert_eq!(files, ["a.pcap", "c.pcap"]);
}

/// Naming a player rewrites the record it was seen in and the records started since the day before it was observed;
/// a record from long before, even one whose text has the member id, is left as it is (it cannot be the same player).
#[test]
fn naming_a_player_rewrites_only_the_records_of_its_time() {
    use meter_store::{DateTimeOffset, IdentitySighting, KnownCharacter, UnidentifiedPlayer};
    let directory = TempDir::new("window");
    let store = EncounterStore::open(directory.path(), false).unwrap();
    let member = "unidentified:9:1";
    let with_member = |id: &str, started_at: &str| {
        let mut record = snapshot(id, started_at, 10.0);
        record["members"][0]["id"] = member.into();
        record["members"][0]["name"] = "Player 9".into();
        record["timeline"][0]["damage"] = json!({member: 10.0});
        record
    };
    for (id, started_at) in [("long-ago", "2026-01-01T10:00:00+00:00"), ("seen-in", "2025-12-01T10:00:00+00:00"), ("same-day", "2026-06-10T09:00:00+00:00"), ("day-before", "2026-06-09T14:00:00+00:00")] {
        store.save(&with_member(id, started_at), false).unwrap();
    }
    let character = uuid::Uuid::from_u128(9);
    let characters = HashMap::from([(character, KnownCharacter { name: "Niner".into(), equipment: None, skills: None })]);
    let observed = DateTimeOffset::parse("2026-06-10T13:00:00+00:00").unwrap().unix_microseconds();
    let player = UnidentifiedPlayer { member_id: member.into(), record_id: Some("seen-in".into()), object_id: 9, equipment: None, candidates: vec![], timestamp: observed, skills: None, visit: Some("v".into()) };
    let sighting = IdentitySighting { character_id: character, object_id: 9, visit: "v".into(), timestamp: observed, method: "chat".into() };
    let resolved = store.observe_identities(&characters, [&player], [&sighting]).unwrap();
    assert_eq!(resolved.len(), 1);
    for (id, renamed) in [("long-ago", false), ("seen-in", true), ("same-day", true), ("day-before", true)] {
        let text = store.get(id).unwrap().unwrap();
        assert_eq!(text.contains("Niner") && text.contains(&character.to_string()) && !text.contains(member), renamed, "{id}: {text}");
    }
}

#[test]
fn deleting_a_run_removes_it_and_its_floor_encounters_but_not_the_record_or_other_runs() {
    let directory = TempDir::new("delete-run");
    let store = EncounterStore::open(directory.path(), false).unwrap();
    store.save(&snapshot("session", "2026-11-01T10:00:00+00:00", 500.0), false).unwrap();
    store.save(&snapshot("floor-1", "2026-11-01T10:01:00+00:00", 100.0), false).unwrap();
    store.save(&snapshot("floor-2", "2026-11-01T10:05:00+00:00", 150.0), false).unwrap();
    store.save(&snapshot("other-floor", "2026-11-01T11:00:00+00:00", 90.0), false).unwrap();
    let run = |id: &str, start: &str, floors: &[&str]| {
        let mut run = json!({
            "id": id, "startedAt": start, "name": "Run", "entranceMapId": "", "entranceMapName": "", "mode": "live", "status": "completed",
            "floors": floors.iter().map(|floor| json!({ "id": floor, "number": 1, "mapId": "", "mapName": "", "encounters": [snapshot(floor, start, 100.0)], "totals": snapshot(floor, start, 100.0) })).collect::<Vec<_>>(),
            "totals": snapshot(id, start, 250.0),
        });
        run["totals"]["id"] = json!(id);
        run
    };
    store.save_dungeon(&run("run-a", "2026-11-01T10:01:00+00:00", &["floor-1", "floor-2"]), false).unwrap();
    store.save_dungeon(&run("run-b", "2026-11-01T11:00:00+00:00", &["other-floor"]), false).unwrap();

    assert!(store.delete_dungeon("run-a").unwrap());
    let runs: Vec<String> = store.list_dungeons().unwrap().into_iter().map(|run| run.id).collect();
    assert_eq!(runs, ["run-b"]);
    let mut encounters: Vec<String> = store.list().unwrap().into_iter().map(|encounter| encounter.id).collect();
    encounters.sort();
    assert_eq!(encounters, ["other-floor", "session"]);
    assert!(!store.delete_dungeon("run-a").unwrap(), "already gone");
}
