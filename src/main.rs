fn main() {
    #[cfg(target_os = "linux")]
    if let Some(status) = spatula::client::run_client_config_proxy_if_invoked() {
        std::process::exit(status);
    }

    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format_timestamp_millis()
        .init();

    if spatula::platform::is_embedded_browser_invocation() {
        log::debug!("running embedded browser subprocess");
        std::process::exit(spatula::platform::run_embedded_browser());
    }

    if std::env::args_os().skip(1).any(|arg| arg == "--cli") {
        eprintln!("The operation CLI has been removed. Open Spatula without --cli.");
        std::process::exit(2);
    }
    if std::env::args_os().skip(1).any(|arg| arg == "--help") {
        println!("Usage: spatula");
        return;
    }

    log::info!("starting spatula launcher");
    spatula::app::run_desktop();
}
