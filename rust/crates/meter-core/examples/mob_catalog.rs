//! Writes the mob catalog shipped with the meter (`assets/game-data/mobs.json`) from an installed game's GameData:
//! `cargo run -p meter-core --example mob_catalog -- <GameData folder> <output>`.

fn main() {
    let mut args = std::env::args().skip(1);
    let (Some(game_data), Some(output)) = (args.next(), args.next()) else {
        eprintln!("usage: mob_catalog <GameData folder> <output mobs.json>");
        std::process::exit(2);
    };
    let game_data = std::path::Path::new(&game_data);
    let mobs = std::fs::read(game_data.join("mobs.bin")).expect("mobs.bin");
    let localization = std::fs::read(game_data.join("localization.bin")).ok();
    let read = meter_core::importer::import_mobs(&mobs, localization.as_deref()).expect("a valid mobs.bin");
    std::fs::write(&output, serde_json::to_string(&read).expect("json")).expect("write");
    println!("{} mobs written to {output}", read.len());
}
