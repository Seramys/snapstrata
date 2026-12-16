// Prevents an extra console window on Windows in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // Headless mode, invoked by Windows Task Scheduler:
    //
    //     Chronos.exe --run-policies
    //
    // Runs every due policy once and exits. Without this the scheduler only
    // ticks while the window is open, so a machine left logged off overnight
    // would silently skip its backups.
    let args: Vec<String> = std::env::args().skip(1).collect();

    // Elevated helper: does the privileged work the UI process cannot, so
    // enabling VSS never has to restart the window.
    if args.iter().any(|a| a == "--helper") {
        // The parent pid is passed so the helper can exit when we are gone.
        let parent_pid = args
            .iter()
            .position(|a| a == "--parent-pid")
            .and_then(|i| args.get(i + 1))
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let code = match chronos_lib::run_helper_process(parent_pid) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("[chronos-helper] {e}");
                1
            }
        };
        std::process::exit(code);
    }

    if args.iter().any(|a| a == "--run-policies") {
        let code = match chronos_lib::run_due_policies_headless() {
            Ok(ran) => {
                eprintln!("[chronos] 已执行 {ran} 条策略");
                0
            }
            Err(e) => {
                eprintln!("[chronos] 调度失败: {e}");
                1
            }
        };
        std::process::exit(code);
    }

    chronos_lib::run()
}
