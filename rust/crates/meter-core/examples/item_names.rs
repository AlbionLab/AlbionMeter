//! Writes the Portuguese item names shipped with the meter (`assets/game-data/item-names-pt.json`: English name →
//! Brazilian Portuguese name) from an installed game's GameData:
//! `cargo run -p meter-core --example item_names -- <GameData folder> <output>`.

fn main() {
    let mut args = std::env::args().skip(1);
    let (Some(game_data), Some(output)) = (args.next(), args.next()) else {
        eprintln!("usage: item_names <GameData folder> <output item-names-pt.json>");
        std::process::exit(2);
    };
    let game_data = std::path::Path::new(&game_data);
    let items = std::fs::read(game_data.join("items.bin")).expect("items.bin");
    let localization = std::fs::read(game_data.join("localization.bin")).expect("localization.bin");
    let names = meter_core::importer::import_item_names(&items, &localization).expect("valid items.bin and localization.bin");
    std::fs::write(&output, serde_json::to_string(&names).expect("json")).expect("write");
    println!("{} names written to {output}", names.len());
}
