fn main() {
    #[cfg(any(
        target_os = "linux",
        all(windows, feature = "windows-client-config-proxy")
    ))]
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

    let args: Vec<String> = std::env::args().collect();
    if args.iter().skip(1).any(|arg| arg == "--help") {
        print_cli_help();
        return;
    }
    if let Some(position) = args.iter().position(|arg| arg == "--cli") {
        let command = args
            .get(position + 1)
            .map(String::as_str)
            .unwrap_or("ensure");
        let track = match release_track_from_args(&args) {
            Ok(track) => track,
            Err(message) => {
                eprintln!("{message}");
                std::process::exit(2);
            }
        };
        std::process::exit(run_cli(command, track));
    }

    log::info!("starting spatula launcher");

    let native_options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([1100.0, 720.0])
            .with_min_inner_size([700.0, 640.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Spatula",
        native_options,
        Box::new(|cc| Ok(Box::new(spatula::app::App::new(cc)))),
    )
    .expect("Spatula window should open");
}

const CLI_USAGE: &str = "usage: spatula --cli <ensure|verify|repair|update|run|launch|clear-sign-in-data|probe-account-region> [--channel pbe|live] [--region REGION]";

fn print_cli_help() {
    println!(
        "Spatula TFT launcher\n\n\
Usage:\n  spatula\n  {CLI_USAGE}\n\n\
Commands:\n  ensure                Install or update the selected channel (default)\n  install               Alias for ensure\n  verify                Verify the managed installation\n  repair                Repair the managed installation\n  update                Update the managed installation\n  run                   Reconcile, authorize, and launch TFTClient\n  launch                Authorize and launch an already-current installation\n  clear-sign-in-data    Delete the dedicated login profile and account record\n  probe-account-region  Report the authenticated account region\n\n\
Options:\n  --channel <CHANNEL>   Select pbe (default) or live\n  --region <REGION>     Live region, required with --channel live\n  --help                Print this help"
    );
}

fn release_track_from_args(args: &[String]) -> Result<spatula::channel::ReleaseTrack, String> {
    use spatula::channel::{LiveRegion, ReleaseTrack, TftChannel};

    let value_after = |flag: &str| {
        args.iter()
            .position(|argument| argument == flag)
            .and_then(|position| args.get(position + 1))
            .map(String::as_str)
    };
    let channel = value_after("--channel").unwrap_or("pbe");
    let channel = channel
        .parse::<TftChannel>()
        .map_err(|()| format!("unknown channel: {channel}; expected pbe or live"))?;
    match (channel, value_after("--region")) {
        (TftChannel::Pbe, None) => Ok(ReleaseTrack::pbe()),
        (TftChannel::Pbe, Some(_)) => Err("--region is valid only with --channel live".to_owned()),
        (TftChannel::Live, None) => {
            Err("--channel live requires an explicit --region (for example BR1)".to_owned())
        }
        (TftChannel::Live, Some(region)) => region
            .parse::<LiveRegion>()
            .map(ReleaseTrack::live)
            .map_err(|()| format!("unsupported live region: {region}")),
    }
}

fn run_cli(command: &str, track: spatula::channel::ReleaseTrack) -> i32 {
    use spatula::operation::OperationRequest;

    if command == "probe-account-region" {
        return match spatula::services::probe_account_region_from_environment() {
            Ok(observation) => {
                println!(
                    "account platform: id_token={} userinfo={}",
                    observation.id_token_platform.as_deref().unwrap_or("absent"),
                    observation.userinfo_platform.as_deref().unwrap_or("absent")
                );
                0
            }
            Err(failure) => {
                eprintln!(
                    "account region probe failed: {} ({failure})",
                    failure.code()
                );
                1
            }
        };
    }

    let request = match command {
        "run" => OperationRequest::Run,
        "ensure" | "install" => OperationRequest::Ensure,
        "verify" => OperationRequest::Verify,
        "repair" => OperationRequest::Repair,
        "update" => OperationRequest::Update,
        "launch" => OperationRequest::Launch,
        "clear-sign-in-data" => OperationRequest::ClearSignInData,
        other => {
            eprintln!("unknown command: {other}\n{CLI_USAGE}");
            return 2;
        }
    };

    if track.channel() == spatula::channel::TftChannel::Live
        && matches!(
            request,
            OperationRequest::Ensure
                | OperationRequest::Verify
                | OperationRequest::Repair
                | OperationRequest::Update
                | OperationRequest::Run
                | OperationRequest::Launch
        )
    {
        let confirmed = spatula::services::probe_account_region_from_environment()
            .and_then(|observation| spatula::services::live_region_from_observation(&observation));
        match confirmed {
            Ok(region) if track == spatula::channel::ReleaseTrack::live(region) => {}
            Ok(region) => {
                eprintln!(
                    "requested Live region {} does not match the authenticated account region {region}",
                    track.configuration_id()
                );
                return 2;
            }
            Err(failure) => {
                eprintln!(
                    "Live region confirmation failed: {} ({failure})",
                    failure.code()
                );
                return 1;
            }
        }
    }

    let operation = match spatula::services::operation_service_for_track_from_environment(track) {
        Ok(operation) => operation,
        Err(failure) => {
            eprintln!("services unavailable: {} ({failure})", failure.code());
            return 1;
        }
    };

    let events = operation.subscribe();
    let id = match operation.request(request) {
        Ok(id) => id,
        Err(error) => {
            eprintln!("operation refused: {error:?}");
            return 1;
        }
    };

    let mut terminal: Option<spatula::operation::OperationOutcome> = None;
    while let Ok(snapshot) = events.recv() {
        if snapshot.operation_id != Some(id) {
            continue;
        }
        match snapshot.progress {
            Some(progress) => log::info!(
                "phase {} progress {}/{}",
                snapshot.phase.label(),
                progress.completed,
                progress
                    .total
                    .map_or_else(|| "?".into(), |total| total.to_string())
            ),
            None => log::info!("phase {}", snapshot.phase.label()),
        }
        if let Some(health) = &snapshot.health {
            log::info!(
                "health {:?}: missing={} damaged={} obsolete={}",
                health.classification,
                health.missing.len(),
                health.damaged.len(),
                health.obsolete.len()
            );
            for path in &health.missing {
                log::info!("missing managed path: {path}");
            }
            for path in &health.damaged {
                log::info!("damaged managed path: {path}");
            }
            for path in &health.obsolete {
                log::info!("obsolete managed path: {path}");
            }
        }
        if let Some(outcome) = snapshot.outcome() {
            terminal = Some(outcome);
            break;
        }
    }

    match terminal {
        Some(spatula::operation::OperationOutcome::Completed) => 0,
        Some(spatula::operation::OperationOutcome::Cancelled) => {
            eprintln!("operation cancelled");
            1
        }
        Some(spatula::operation::OperationOutcome::Failed(failure)) => {
            eprintln!("operation failed: {} ({failure})", failure.code());
            1
        }
        None => {
            eprintln!("operation service closed before completing");
            1
        }
    }
}
