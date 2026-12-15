use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use winit::application::ApplicationHandler;
use winit::dpi::{PhysicalPosition, Size};
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::{Window, WindowId};
use wry::{PageLoadEvent, Rect, WebContext, WebView, WebViewBuilder};

use crate::auth::{
    AuthorizationBroker, BrokerFailure, BrokerRequest, CALLBACK_URI, CallbackNavigation,
};
use crate::operation::CancellationToken;

const BROKER_ARGUMENT: &str = "--spatula-embedded-auth";
const PROFILE_ENVIRONMENT: &str = "SPATULA_EMBEDDED_AUTH_PROFILE";
const INTERACTIVE_ENVIRONMENT: &str = "SPATULA_EMBEDDED_AUTH_INTERACTIVE";
const RIOT_AUTH_ORIGIN: &str = "https://auth.riotgames.com";
const RIOT_SESSION_COOKIE: &str = "ssid";
const WINDOW_SHOWN_TOKEN: &str = "spatula:window-shown";

pub struct EmbeddedBrowserBroker;

impl AuthorizationBroker for EmbeddedBrowserBroker {
    fn authorize(
        &self,
        mut request: BrokerRequest<'_>,
        cancellation: &CancellationToken,
    ) -> Result<CallbackNavigation, BrokerFailure> {
        let timeout = request
            .deadline()
            .checked_duration_since(Instant::now())
            .ok_or(BrokerFailure::TimedOut)?;
        let executable = std::env::current_exe().map_err(|_| BrokerFailure::Unavailable)?;
        // Only the AppImage needs a private filesystem view for WebKit's helpers.
        #[cfg(target_os = "linux")]
        let executable = if option_env!("SPATULA_APPIMAGE").is_some() {
            executable.with_file_name("spatula-webkit")
        } else {
            executable
        };
        let mut child = Command::new(executable)
            .arg(BROKER_ARGUMENT)
            .env(PROFILE_ENVIRONMENT, request.profile_path())
            .env(
                INTERACTIVE_ENVIRONMENT,
                if request.is_interactive() { "1" } else { "0" },
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| BrokerFailure::Unavailable)?;

        let mut input = child.stdin.take().ok_or(BrokerFailure::Browser)?;
        writeln!(input, "{}", timeout.as_millis()).map_err(|_| BrokerFailure::Browser)?;
        writeln!(input, "{}", request.authorization_url().as_str())
            .map_err(|_| BrokerFailure::Browser)?;
        drop(input);

        let output = child.stdout.take().ok_or(BrokerFailure::Browser)?;
        let (sender, receiver) = mpsc::channel();
        let mut on_visible = request.take_on_visible();
        thread::Builder::new()
            .name("spatula-auth-result".to_string())
            .spawn(move || {
                let mut reader = BufReader::new(output);
                let mut callback = String::new();
                let result = (|| -> Result<(), ()> {
                    let mut line = String::new();
                    reader.read_line(&mut line).map_err(|_| ())?;
                    if line.trim() == WINDOW_SHOWN_TOKEN {
                        if let Some(reveal) = on_visible.take() {
                            reveal();
                        }
                        reader.read_line(&mut callback).map_err(|_| ())?;
                    } else {
                        callback = line;
                    }
                    Ok(())
                })();
                let _ = sender.send(result.map(|()| callback));
            })
            .map_err(|_| BrokerFailure::Browser)?;

        loop {
            if cancellation.is_cancelled() {
                stop_child(&mut child);
                return Err(BrokerFailure::Cancelled);
            }
            if Instant::now() >= request.deadline() {
                stop_child(&mut child);
                return Err(BrokerFailure::TimedOut);
            }
            if let Ok(result) = receiver.try_recv() {
                let status = child.wait().map_err(|_| BrokerFailure::Browser)?;
                let callback = result.map_err(|_| BrokerFailure::Browser)?;
                if !status.success() || callback.trim().is_empty() {
                    return Err(BrokerFailure::Browser);
                }
                return Ok(CallbackNavigation::new(
                    callback.trim_end().to_string(),
                    "localhost".to_string(),
                ));
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
}

fn stop_child(child: &mut std::process::Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[derive(Debug)]
enum BrowserEvent {
    Callback(String),
    Reveal,
    Timeout,
}

struct BrowserApplication {
    authorization_url: Option<String>,
    profile_path: std::path::PathBuf,
    proxy: EventLoopProxy<BrowserEvent>,
    callback: Option<String>,
    webview: Option<WebView>,
    context: Option<WebContext>,
    window: Option<Arc<Window>>,
    cookie_probe_pending: bool,
    shown_reported: bool,
    interactive: bool,
}

impl BrowserApplication {
    fn probe_session_cookies(&mut self, event_loop: &ActiveEventLoop) {
        let session_present = self
            .webview
            .as_ref()
            .and_then(|webview| webview.cookies_for_url(RIOT_AUTH_ORIGIN).ok())
            .is_some_and(|cookies| {
                cookies
                    .iter()
                    .any(|cookie| cookie.name() == RIOT_SESSION_COOKIE)
            });
        if !session_present {
            self.reveal_or_exit(event_loop);
        }
    }

    fn reveal_or_exit(&mut self, event_loop: &ActiveEventLoop) {
        if self.interactive {
            self.reveal_window();
            self.report_window_shown();
        } else {
            event_loop.exit();
        }
    }

    fn reveal_window(&self) {
        if let Some(window) = &self.window {
            window.set_visible(true);
            window.focus_window();
        }
    }

    fn report_window_shown(&mut self) {
        if !self.shown_reported {
            self.shown_reported = true;
            let _ = writeln!(std::io::stdout().lock(), "{WINDOW_SHOWN_TOKEN}");
        }
    }
}

impl ApplicationHandler<BrowserEvent> for BrowserApplication {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let Ok(window) = event_loop.create_window(
            Window::default_attributes()
                .with_title("Sign in to Riot Games")
                .with_inner_size(winit::dpi::LogicalSize::new(980.0, 720.0))
                .with_visible(false),
        ) else {
            event_loop.exit();
            return;
        };
        let window = Arc::new(window);
        let mut context = WebContext::new(Some(self.profile_path.clone()));
        let proxy = self.proxy.clone();
        let load_proxy = proxy.clone();
        let Some(url) = self.authorization_url.take() else {
            event_loop.exit();
            return;
        };
        let webview = WebViewBuilder::new_with_web_context(&mut context)
            .with_bounds(Rect {
                position: PhysicalPosition::new(0, 0).into(),
                size: window.inner_size().into(),
            })
            .with_navigation_handler(move |url| {
                if is_callback_navigation(&url) {
                    let _ = proxy.send_event(BrowserEvent::Callback(url));
                    false
                } else {
                    true
                }
            })
            .with_on_page_load_handler(move |event, _url| {
                if matches!(event, PageLoadEvent::Finished) {
                    let _ = load_proxy.send_event(BrowserEvent::Reveal);
                }
            })
            .with_url(url)
            .build_as_child(&window);
        match webview {
            Ok(webview) => {
                self.webview = Some(webview);
                self.context = Some(context);
                self.window = Some(window);
            }
            Err(_) => event_loop.exit(),
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        if matches!(event, WindowEvent::CloseRequested) {
            event_loop.exit();
        }
        if let WindowEvent::Resized(size) = event
            && let Some(webview) = &self.webview
        {
            let _ = webview.set_bounds(Rect {
                position: PhysicalPosition::new(0, 0).into(),
                size: Size::from(size),
            });
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: BrowserEvent) {
        match event {
            BrowserEvent::Callback(url) => {
                self.callback = Some(url);
                event_loop.exit();
            }
            BrowserEvent::Reveal => {
                if self.callback.is_none() {
                    self.reveal_or_exit(event_loop);
                }
            }
            BrowserEvent::Timeout => event_loop.exit(),
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "linux")]
        while gtk::events_pending() {
            gtk::main_iteration_do(false);
        }
        if self.cookie_probe_pending {
            self.cookie_probe_pending = false;
            self.probe_session_cookies(event_loop);
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(
            Instant::now() + Duration::from_millis(10),
        ));
    }
}

fn is_callback_navigation(url: &str) -> bool {
    let without_fragment = url.split_once('#').map_or(url, |(target, _)| target);
    without_fragment
        .split_once('?')
        .map_or(without_fragment, |(target, _)| target)
        == CALLBACK_URI
}

pub fn is_embedded_browser_invocation() -> bool {
    std::env::args_os()
        .nth(1)
        .is_some_and(|argument| argument == BROKER_ARGUMENT)
}

pub fn run_embedded_browser() -> i32 {
    let profile_path = match std::env::var_os(PROFILE_ENVIRONMENT) {
        Some(path) => std::path::PathBuf::from(path),
        None => return 2,
    };
    let mut lines = BufReader::new(std::io::stdin().lock()).lines();
    let timeout = match lines
        .next()
        .and_then(Result::ok)
        .and_then(|value| value.parse::<u128>().ok())
    {
        Some(milliseconds) if milliseconds > 0_u128 => {
            Duration::from_millis(milliseconds.min(u64::MAX as u128) as u64)
        }
        _ => return 2,
    };
    let authorization_url = match lines.next().and_then(Result::ok) {
        Some(url) if url.starts_with("https://auth.riotgames.com/authorize?") => url,
        _ => return 2,
    };
    if prepare_browser().is_err() {
        return 1;
    }
    let Ok(event_loop) = build_event_loop() else {
        return 1;
    };
    let proxy = event_loop.create_proxy();
    let timeout_proxy = proxy.clone();
    thread::spawn(move || {
        thread::sleep(timeout);
        let _ = timeout_proxy.send_event(BrowserEvent::Timeout);
    });
    let mut application = BrowserApplication {
        authorization_url: Some(authorization_url),
        profile_path,
        proxy,
        callback: None,
        webview: None,
        context: None,
        window: None,
        cookie_probe_pending: true,
        shown_reported: false,
        interactive: std::env::var_os(INTERACTIVE_ENVIRONMENT).is_some_and(|value| value == "1"),
    };
    if event_loop.run_app(&mut application).is_err() {
        return 1;
    }
    match application.callback {
        Some(callback) if writeln!(std::io::stdout().lock(), "{callback}").is_ok() => 0,
        _ => 1,
    }
}

fn build_event_loop() -> Result<EventLoop<BrowserEvent>, winit::error::EventLoopError> {
    let mut builder = EventLoop::<BrowserEvent>::with_user_event();
    #[cfg(target_os = "linux")]
    {
        use winit::platform::x11::EventLoopBuilderExtX11;
        builder.with_x11();
    }
    builder.build()
}

#[cfg(target_os = "linux")]
fn prepare_browser() -> Result<(), ()> {
    use gtk::prelude::DisplayExtManual;
    unsafe { std::env::set_var("GDK_BACKEND", "x11") };
    gtk::init().map_err(|_| ())?;
    if gtk::gdk::Display::default().is_none_or(|display| display.backend().is_wayland()) {
        return Err(());
    }
    winit::platform::x11::register_xlib_error_hook(Box::new(|_display, error| {
        let error = error.cast::<x11_dl::xlib::XErrorEvent>();
        (unsafe { (*error).error_code }) == 170
    }));
    Ok(())
}

#[cfg(windows)]
fn prepare_browser() -> Result<(), ()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::is_callback_navigation;

    #[test]
    fn intercepts_only_the_exact_callback_target() {
        assert!(is_callback_navigation(
            "http://localhost/redirect?code=one&state=two"
        ));
        assert!(is_callback_navigation(
            "http://localhost/redirect#access_token=one&id_token=two"
        ));
        assert!(is_callback_navigation(
            "http://localhost/redirect?code=one#access_token=two"
        ));
        assert!(!is_callback_navigation(
            "http://localhost.evil/redirect?code=one"
        ));
        assert!(!is_callback_navigation(
            "https://localhost/redirect?code=one"
        ));
        assert!(!is_callback_navigation("http://localhost/other?code=one"));
    }
}
