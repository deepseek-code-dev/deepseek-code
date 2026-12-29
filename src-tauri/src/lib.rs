//! Desktop adapters. Shared types and server modules are re-exported from
//! `deepseek-code-runtime` and `deepseek-code-server` for existing integrations.
pub use deepseek_code_core::*;
pub use deepseek_code_server::{
    api, app_data_dir, bridge, build_runtime, launch_permissions, updater, SystemStatus,
    WORKER_STACK_SIZE,
};
pub mod commands;
pub mod remotion;
pub mod secure_storage;
pub mod webview_data;

/// Makes Tauri run its async work on `build_runtime()`. Call before the Tauri
/// builder starts; the runtime lives for the rest of the process.
pub fn use_large_stack_runtime() {
    match build_runtime() {
        Ok(runtime) => {
            let runtime: &'static tokio::runtime::Runtime = Box::leak(Box::new(runtime));
            tauri::async_runtime::set(runtime.handle().clone());
        }
        Err(error) => tracing::error!(module = "Runtime", "Using the default runtime: {error}"),
    }
}

/// Starts the host resource monitor on the Desktop runtime.
///
/// Tauri's setup callback runs outside the async runtime, so that path enters
/// the shared runtime explicitly; a caller already inside one starts directly.
/// The monitor stays disabled when its configuration disables it.
pub fn start_resource_monitor(
    data_dir: &std::path::Path,
    workspace: std::path::PathBuf,
) -> deepseek_code_core::services::resource_monitor::ResourceMonitor {
    use deepseek_code_core::services::resource_monitor::{ResourceMonitor, ResourceMonitorConfig};
    let config = ResourceMonitorConfig::load(data_dir);
    let data_dir = data_dir.to_path_buf();
    if tokio::runtime::Handle::try_current().is_ok() {
        ResourceMonitor::start(config, workspace, data_dir)
    } else {
        tauri::async_runtime::block_on(async move {
            ResourceMonitor::start(config, workspace, data_dir)
        })
    }
}

/// Android and iOS entry point.
///
/// The app runs the engine in-process: the Bridge listens on loopback with a
/// per-process key, exactly like Desktop, and stores data in the app's private
/// directory. The login screen can instead connect the app to a dc-server.
#[cfg(mobile)]
#[tauri::mobile_entry_point]
pub fn mobile_main() {
    use tauri::Manager;
    deepseek_code_core::subprocess::ignore_broken_pipes();
    // stderr reaches logcat (tag RustStdoutStderr) on Android.
    let _ = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_env_filter(tracing_subscriber::EnvFilter::new("warn,LinuxEnv=info,Bridge=info"))
        .try_init();
    // Darwin refuses more than 10240 even where it reports no limit.
    #[cfg(target_os = "ios")]
    if let Err(error) = deepseek_code_core::subprocess::raise_open_files(10_240) {
        tracing::warn!("Cannot raise the open file limit: {error}");
    }
    use_large_stack_runtime();
    let result = tauri::Builder::default()
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_haptics::init())
        .plugin(tauri_plugin_barcode_scanner::init())
        .invoke_handler(tauri::generate_handler![
            commands::get_bridge_endpoint,
            commands::peripheral::voice_setup_local,
            commands::peripheral::voice_begin,
            commands::peripheral::voice_cancel,
            commands::peripheral::voice_transcribe,
        ])
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&data_dir)?;
            app.manage(commands::peripheral::PeripheralHost::default());
            start_mobile_bridge(data_dir, app.handle().clone());
            Ok(())
        })
        .run(tauri::generate_context!());
    if let Err(error) = result {
        tracing::error!(module = "FATAL", error = %error);
    }
}

/// Starts the in-process Bridge used by the mobile app's local mode.
#[cfg(mobile)]
fn start_mobile_bridge(data_dir: std::path::PathBuf, app: tauri::AppHandle) {
    use tauri::Manager;
    // The engine, tools and runtime paths resolve the data directory and home
    // from the environment; Android apps have neither by default.
    std::env::set_var("DEEPSEEK_CODE_DATA_DIR", &data_dir);
    if std::env::var_os("HOME").is_none() {
        std::env::set_var("HOME", &data_dir);
    }
    prepare_linux_environment(&data_dir);
    #[cfg(target_os = "ios")]
    offer_python(&data_dir);
    tauri::async_runtime::spawn(async move {
        let bridge = match bridge::BridgeServer::open_mobile(data_dir) {
            Ok(bridge) => bridge,
            Err(error) => return tracing::error!(module = "Bridge", "Cannot open database: {error}"),
        };
        app.manage(bridge.mobile_stores());
        if let Err(error) = bridge.start(30085).await {
            tracing::error!(module = "Bridge", "Server failed to start: {error}");
        }
    });
}

/// Gives Bash scripts the Python that `scripts/embed-ios-python.sh` put into the app.
#[cfg(target_os = "ios")]
fn offer_python(data_dir: &std::path::Path) {
    let Some(app) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(ToOwned::to_owned)) else {
        return;
    };
    let library = app.join("Frameworks/Python.framework/Python");
    if !library.is_file() {
        return tracing::warn!(module = "Python", "Python is not bundled in this build");
    }
    let home = app.join("python");
    // iOS has no certificate file that OpenSSL could read.
    std::env::set_var("SSL_CERT_FILE", home.join("cacert.pem"));
    deepseek_code_core::tools::host_commands::register(deepseek_code_embedded_python::commands(
        deepseek_code_embedded_python::Files {
            library,
            home,
            packages: data_dir.join("resources/python-packages"),
            cache: data_dir.join("cache/python"),
        },
    ));
}

/// Directory the APK's native libraries were extracted to: the only app
/// location Android allows to execute, where PRoot ships as `libproot.so`.
#[cfg(mobile)]
fn native_library_dir() -> Option<std::path::PathBuf> {
    let maps = std::fs::read_to_string("/proc/self/maps").ok()?;
    maps.lines()
        .filter_map(|line| line.split_whitespace().nth(5))
        .find(|path| path.ends_with("/libdeepseek_desktop_tauri_lib.so"))
        .and_then(|path| std::path::Path::new(path).parent().map(std::path::Path::to_path_buf))
}

/// Points the engine at the bundled PRoot and installs the Ubuntu root
/// filesystem on first launch, so model commands get a full Linux userland.
/// Until it is ready, commands run in the system shell.
#[cfg(mobile)]
fn prepare_linux_environment(data_dir: &std::path::Path) {
    use deepseek_code_core::tools::linux_env;
    let Some(libs) = native_library_dir() else {
        return tracing::warn!(module = "LinuxEnv", "Native library directory not found");
    };
    let proot = libs.join("libproot.so");
    if !proot.is_file() {
        return tracing::warn!(module = "LinuxEnv", "PRoot is not bundled in this build");
    }
    let rootfs = deepseek_code_core::data_layout::DataLayout::from_root(data_dir).linux_rootfs();
    std::env::set_var(linux_env::PROOT_ENV, &proot);
    std::env::set_var(linux_env::LOADER_ENV, libs.join("libproot-loader.so"));
    std::env::set_var(linux_env::ROOTFS_ENV, &rootfs);
    let Some((url, sha256)) = linux_env::default_rootfs() else { return };
    tauri::async_runtime::spawn(async move {
        tracing::info!(module = "LinuxEnv", "Installing Ubuntu environment");
        match linux_env::install(&rootfs, url, sha256).await {
            Ok(()) => tracing::info!(module = "LinuxEnv", "Ubuntu environment ready"),
            Err(error) => tracing::error!(module = "LinuxEnv", "Install failed: {error:#}"),
        }
    });
}
