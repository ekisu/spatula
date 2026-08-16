use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use winit::{
    application::ApplicationHandler,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy},
    window::{Window, WindowId},
};
use wry::{PageLoadEvent, WebViewBuilder};

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Mode {
    Block,
    Allow,
    HiddenAuto,
    HiddenLogin,
}

#[derive(Clone, Copy, Debug)]
enum ProbeEvent {
    Finish,
}

struct Probe {
    mode: Mode,
    callback_url: String,
    start_url: Option<String>,
    callback_observed: Arc<AtomicBool>,
    connection_observed: Arc<AtomicBool>,
    reveal_called: Arc<AtomicBool>,
    listener: Option<TcpListener>,
    proxy: EventLoopProxy<ProbeEvent>,
    window: Option<Arc<Window>>,
    webview: Option<wry::WebView>,
}

impl ApplicationHandler<ProbeEvent> for Probe {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        match self.mode {
            Mode::Block | Mode::Allow => self.build_canary_probe(event_loop),
            Mode::HiddenAuto | Mode::HiddenLogin => self.build_hidden_probe(event_loop),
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
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: ProbeEvent) {
        match event {
            ProbeEvent::Finish => event_loop.exit(),
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "linux")]
        while gtk::events_pending() {
            gtk::main_iteration_do(false);
        }

        event_loop.set_control_flow(ControlFlow::WaitUntil(
            Instant::now() + Duration::from_millis(10),
        ));
    }
}

impl Probe {
    fn build_canary_probe(&mut self, event_loop: &ActiveEventLoop) {
        let window = Arc::new(
            event_loop
                .create_window(Window::default_attributes().with_title("Webview redirect probe"))
                .expect("create probe window"),
        );
        let callback_url = self.callback_url.clone();
        let expected_callback = callback_url.clone();
        let callback_observed = Arc::clone(&self.callback_observed);
        let allow_callback = self.mode == Mode::Allow;
        let html = format!(
            "<script>window.addEventListener('load', () => window.location.assign('{callback_url}'));</script>"
        );

        let webview = WebViewBuilder::new()
            .with_incognito(true)
            .with_navigation_handler(move |url| {
                if url == expected_callback {
                    callback_observed.store(true, Ordering::SeqCst);
                    allow_callback
                } else {
                    true
                }
            })
            .with_html(html)
            .build_as_child(&window)
            .expect("create child webview");

        self.window = Some(window);
        self.webview = Some(webview);

        let listener = self.listener.take().expect("take canary listener");
        let connection_observed = Arc::clone(&self.connection_observed);
        let proxy = self.proxy.clone();
        thread::spawn(move || {
            let deadline = Instant::now() + PROBE_TIMEOUT;
            while Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _peer)) => {
                        connection_observed.store(true, Ordering::SeqCst);
                        let _ = stream.write_all(
                            b"HTTP/1.1 204 No Content\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
                        );
                        break;
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("accept canary connection: {error}"),
                }
            }
            thread::sleep(Duration::from_millis(100));
            let _ = proxy.send_event(ProbeEvent::Finish);
        });
    }

    fn build_hidden_probe(&mut self, event_loop: &ActiveEventLoop) {
        let window = Arc::new(
            event_loop
                .create_window(
                    Window::default_attributes()
                        .with_title("Webview hidden probe")
                        .with_visible(false),
                )
                .expect("create hidden probe window"),
        );
        let start_url = self.start_url.take().expect("take start url");
        let expected_callback = self.callback_url.clone();
        let callback_observed = Arc::clone(&self.callback_observed);
        let reveal_called = Arc::clone(&self.reveal_called);
        let webview_window = Arc::clone(&window);
        let proxy = self.proxy.clone();
        let finish_on_callback = self.mode == Mode::HiddenAuto;

        let webview = WebViewBuilder::new()
            .with_incognito(true)
            .with_navigation_handler(move |url| {
                if url == expected_callback {
                    callback_observed.store(true, Ordering::SeqCst);
                    if finish_on_callback {
                        let _ = proxy.send_event(ProbeEvent::Finish);
                    }
                    false
                } else {
                    true
                }
            })
            .with_on_page_load_handler(move |event, _url| {
                if matches!(event, PageLoadEvent::Finished) {
                    reveal_called.store(true, Ordering::SeqCst);
                    let _ = webview_window.set_visible(true);
                }
            })
            .with_url(start_url)
            .build_as_child(&window)
            .expect("create hidden child webview");

        self.window = Some(window);
        self.webview = Some(webview);

        let listener = self.listener.take().expect("take server listener");
        let callback_url = self.callback_url.clone();
        let connection_observed = Arc::clone(&self.connection_observed);
        let proxy = self.proxy.clone();
        thread::spawn(move || {
            let deadline = Instant::now() + PROBE_TIMEOUT;
            while Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _peer)) => {
                        serve(&mut stream, &callback_url, &connection_observed);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("accept server connection: {error}"),
                }
            }
            thread::sleep(Duration::from_millis(100));
            let _ = proxy.send_event(ProbeEvent::Finish);
        });
    }
}

fn serve(stream: &mut TcpStream, callback_url: &str, connection_observed: &AtomicBool) {
    let mut buffer = [0_u8; 8192];
    let read = stream.read(&mut buffer).unwrap_or(0);
    let head = String::from_utf8_lossy(&buffer[..read]);
    let target = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("");
    if target.starts_with("/callback") {
        connection_observed.store(true, Ordering::SeqCst);
        let _ = stream.write_all(
            b"HTTP/1.1 204 No Content\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
        );
    } else if target.starts_with("/login") {
        let body = b"<html><body><h1>sign in</h1></body></html>";
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(body);
    } else if target.starts_with("/redirect") {
        let _ = write!(
            stream,
            "HTTP/1.1 302 Found\r\nLocation: {callback_url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
    }
}

fn main() -> ExitCode {
    let mode = std::env::args()
        .skip(1)
        .fold(Mode::Block, |mode, argument| match argument.as_str() {
            "--allow" => Mode::Allow,
            "--hidden-auto" => Mode::HiddenAuto,
            "--hidden-login" => Mode::HiddenLogin,
            _ => mode,
        });

    #[cfg(target_os = "linux")]
    {
        use gtk::prelude::DisplayExtManual;

        gtk::init().expect("initialize GTK");
        if gtk::gdk::Display::default()
            .expect("open display")
            .backend()
            .is_wayland()
        {
            eprintln!("probe requires X11/XWayland because Wry cannot use a raw Wayland window");
            return ExitCode::FAILURE;
        }

        winit::platform::x11::register_xlib_error_hook(Box::new(|_display, error| {
            let error = error.cast::<x11_dl::xlib::XErrorEvent>();
            // WebKitGTK may destroy its child before winit processes the focus event.
            (unsafe { (*error).error_code }) == 170
        }));
    }

    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind listener");
    listener
        .set_nonblocking(true)
        .expect("make listener nonblocking");
    let port = listener.local_addr().expect("read address").port();
    let hidden = matches!(mode, Mode::HiddenAuto | Mode::HiddenLogin);
    let callback_url = if hidden {
        format!("http://127.0.0.1:{port}/callback?code=synthetic&state=synthetic")
    } else {
        format!("http://127.0.0.1:{port}/redirect?code=synthetic&state=synthetic")
    };
    let start_url = match mode {
        Mode::HiddenAuto => Some(format!("http://127.0.0.1:{port}/redirect")),
        Mode::HiddenLogin => Some(format!("http://127.0.0.1:{port}/login")),
        _ => None,
    };

    let callback_observed = Arc::new(AtomicBool::new(false));
    let connection_observed = Arc::new(AtomicBool::new(false));
    let reveal_called = Arc::new(AtomicBool::new(false));
    let event_loop = build_event_loop();
    let proxy = event_loop.create_proxy();

    let mut probe = Probe {
        mode,
        callback_url,
        start_url,
        callback_observed: Arc::clone(&callback_observed),
        connection_observed: Arc::clone(&connection_observed),
        reveal_called: Arc::clone(&reveal_called),
        listener: Some(listener),
        proxy,
        window: None,
        webview: None,
    };
    event_loop
        .run_app(&mut probe)
        .expect("run probe event loop");

    let callback_observed = callback_observed.load(Ordering::SeqCst);
    let connection_observed = connection_observed.load(Ordering::SeqCst);
    let reveal_called = reveal_called.load(Ordering::SeqCst);
    let (passed, label) = match mode {
        Mode::Block => (callback_observed && !connection_observed, "block"),
        Mode::Allow => (callback_observed && connection_observed, "allow"),
        Mode::HiddenAuto => (
            callback_observed && !connection_observed && !reveal_called,
            "hidden-auto",
        ),
        Mode::HiddenLogin => (reveal_called && !callback_observed, "hidden-login"),
    };
    println!(
        "mode={label} callback_observed={callback_observed} connection_observed={connection_observed} reveal_called={reveal_called} result={}",
        if passed { "pass" } else { "fail" },
    );

    if passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn build_event_loop() -> EventLoop<ProbeEvent> {
    let mut builder = EventLoop::<ProbeEvent>::with_user_event();

    #[cfg(target_os = "linux")]
    {
        use winit::platform::x11::EventLoopBuilderExtX11;

        builder.with_x11();
    }

    builder.build().expect("build event loop")
}
