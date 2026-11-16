//! `plethora-headless`: Plethora's library upkeep with no window.
//! All of the logic lives in `plethora_tauri_lib::headless`.

fn main() {
    std::process::exit(plethora_tauri_lib::headless::main());
}
