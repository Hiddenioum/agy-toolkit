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
        Some("--smoke-test-win-shim") => {
            let Some(dir) = std::env::args_os().nth(2) else {
                eprintln!("Missing directory argument for --smoke-test-win-shim");
                std::process::exit(2);
            };
            if let Err(err) =
                agy_toolkit::patches::smoke_test_windows_proxy_shim(std::path::Path::new(&dir))
            {
                eprintln!("Windows proxy shim smoke test failed: {err}");
                std::process::exit(1);
            }
            println!("Windows proxy shim smoke test passed.");
            return;
        }
        _ => {}
    }
    agy_toolkit::run();
}
