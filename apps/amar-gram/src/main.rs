#![forbid(unsafe_code)]
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use uploader_engine::AppPaths;

fn main() -> eframe::Result {
    install_tracing();

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(4)
        .enable_all()
        .thread_name("amar-gram")
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("Could not start the async runtime: {error}");
            std::process::exit(1);
        }
    };

    let paths = AppPaths::discover();
    let _instance_lock = match paths.try_lock_instance() {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            tracing::warn!(directory = %paths.dir.display(), "another Amar Gram instance is already running");
            uploader_ui::show_already_running_dialog();
            return Ok(());
        }
        Err(error) => {
            tracing::error!(%error, "could not acquire instance lock");
            uploader_ui::show_startup_error_dialog(&format!(
                "Could not lock the Amar Gram profile directory ({}):\n{error}",
                paths.dir.display()
            ));
            return Ok(());
        }
    };
    tracing::info!(directory = %paths.dir.display(), "starting Amar Gram");
    let handle = runtime.block_on(async { uploader_engine::start(paths) });

    // The runtime stays on the stack for the entire GUI lifetime: all engine tasks
    // are driven by its worker threads while eframe blocks the main thread.
    let result = uploader_ui::run(handle);
    runtime.shutdown_timeout(std::time::Duration::from_millis(750));
    result
}

fn install_tracing() {
    use tracing_subscriber::EnvFilter;

    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        if cfg!(debug_assertions) {
            EnvFilter::new("info,amar_gram=debug,uploader_engine=debug")
        } else {
            EnvFilter::new("warn,amar_gram=info,uploader_engine=warn")
        }
    });
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(true)
        .with_ansi(false)
        .try_init();
}
