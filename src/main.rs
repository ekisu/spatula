fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format_timestamp_millis()
        .init();

    if spatula::platform::is_embedded_browser_invocation() {
        log::debug!("running embedded browser subprocess");
        std::process::exit(spatula::platform::run_embedded_browser());
    }

    let args: Vec<String> = std::env::args().collect();
    if let Some(position) = args.iter().position(|arg| arg == "--cli") {
        let command = args
            .get(position + 1)
            .map(String::as_str)
            .unwrap_or("ensure");
        std::process::exit(run_cli(command));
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

fn run_cli(command: &str) -> i32 {
    use spatula::operation::OperationRequest;

    let request = match command {
        "run" => OperationRequest::Run,
        "ensure" | "install" => OperationRequest::Ensure,
        "verify" => OperationRequest::Verify,
        "repair" => OperationRequest::Repair,
        "update" => OperationRequest::Update,
        "launch" => OperationRequest::Launch,
        "clear-sign-in-data" => OperationRequest::ClearSignInData,
        other => {
            eprintln!(
                "unknown command: {other}\nusage: spatula --cli <ensure|verify|repair|update|run|launch|clear-sign-in-data>"
            );
            return 2;
        }
    };

    let operation = match spatula::services::operation_service_from_environment() {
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
