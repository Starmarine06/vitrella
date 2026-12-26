//! Example app and test host for the library.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use vitrella::{Builder, Url, WebView, init_process, trace};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::window::{Window, WindowId, WindowLevel};

const DEFAULT_PAGE: &str = "data:text/html,<h1>Hello from Servo</h1>";

/// Set a while after the page is ready, when VITRELLA_MEMORY_REPORT asks for a report.
static REPORT_DUE: AtomicBool = AtomicBool::new(false);

struct App {
    url: Url,
    proxy: EventLoopProxy<()>,
    webview: Option<WebView>,
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.webview.is_some() {
            return;
        }
        let attributes = Window::default_attributes()
            .with_title("vitrella")
            // Covered windows get throttled, which skews timings.
            .with_window_level(WindowLevel::AlwaysOnTop);
        let window = Arc::new(event_loop.create_window(attributes).expect("window"));
        trace("window");
        let proxy = self.proxy.clone();
        let report_proxy = self.proxy.clone();
        // VITRELLA_ASSETS=<folder> serves that folder as app://localhost/.
        let mut builder = Builder::new(self.url.clone());
        if let Some(dir) = std::env::var_os("VITRELLA_ASSETS") {
            builder = builder.with_asset_dir("app", dir);
        }
        let webview = builder
            .with_multiprocess(std::env::var_os("VITRELLA_MULTIPROCESS").is_some())
            .with_ipc_handler(|text, page| {
                println!("ipc:{text}");
                if text == "ping" {
                    page.evaluate_script("window.onHostMessage?.('pong')");
                }
            })
            .with_document_title_changed_handler(move |title| {
                // The benchmark page sets this title once it has rendered.
                if title == "ready" {
                    println!("ready");
                    trace("ready");
                    if std::env::var_os("VITRELLA_MEMORY_REPORT").is_some() {
                        let proxy = report_proxy.clone();
                        std::thread::spawn(move || {
                            std::thread::sleep(Duration::from_secs(6));
                            REPORT_DUE.store(true, Ordering::Relaxed);
                            let _ = proxy.send_event(());
                        });
                    }
                }
            })
            // Fails only while the app is shutting down.
            .build(window, move || {
                let _ = proxy.send_event(());
            });
        self.webview = Some(webview);
    }

    fn user_event(&mut self, _: &ActiveEventLoop, _: ()) {
        if let Some(webview) = &self.webview {
            webview.pump();
            if REPORT_DUE.swap(false, Ordering::Relaxed) {
                webview.memory_report(|reports| {
                    for (path, bytes) in reports {
                        println!("mem {bytes} {path}");
                    }
                });
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        if let WindowEvent::CloseRequested = event {
            event_loop.exit();
        } else if let Some(webview) = &self.webview {
            webview.handle_window_event(&event);
        }
    }
}

fn main() {
    init_process();
    let url = std::env::args().nth(1).unwrap_or_else(|| DEFAULT_PAGE.into());
    let url = Url::parse(&url).expect("valid URL");
    let event_loop = EventLoop::new().expect("event loop");
    let mut app = App { url, proxy: event_loop.create_proxy(), webview: None };
    event_loop.run_app(&mut app).expect("run");
}
