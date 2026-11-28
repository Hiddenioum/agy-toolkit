#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("--list-installations") => {
            agy_toolkit::print_installations();
            return;
        }
        Some("--generate-updater-keypair") => {
            agy_toolkit::updater::print_generated_keypair();
            return;
        }
        _ => {}
    }
    agy_toolkit::run();
}
