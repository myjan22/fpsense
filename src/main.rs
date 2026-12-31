#![windows_subsystem = "windows"]

mod config;
mod core;
mod crash;
mod events;
mod history;
mod ipc;
mod perf;
mod render;
mod rtss;
mod sensors;
mod session;
mod ui;
mod update;
mod util;

use crate::core::Start;

/// One executable, several roles: core (default), `--ui` manager window, `--collect-dumps` elevated helper.
fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let number = |i: usize| args.get(i).and_then(|a| a.to_str()?.parse().ok()).unwrap_or(0);
    match args.first().and_then(|a| a.to_str()) {
        Some("--collect-dumps") if args.len() == 2 => core::collect_dumps(args[1].as_ref()),
        Some("--ui") => ui::main(),
        Some("--sensors") => sensors::main(number(1)),
        Some("--fps") => {
            ipc::set_instance(args.get(2).map_or(String::new(), |a| a.to_string_lossy().into_owned()));
            sensors::fps_main(number(1));
        }
        Some("--background") => core::main(Start::Background),
        Some("--updated") => core::main(Start::Updated),
        _ => core::main(Start::Normal),
    }
}
