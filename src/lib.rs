//! A small wry-like wrapper around Servo for winit applications on Windows.
//!
//! The application owns the event loop. Call [`init_process`] first thing in `main`, build a
//! [`WebView`] on a window with [`Builder`], forward window events to
//! [`WebView::handle_window_event`], and call [`WebView::pump`] whenever the waker fires.
//!
//! # Security
//!
//! Servo has no sandbox on Windows. Use this library for pages you control, not for arbitrary
//! websites. What the library does enforce:
//!
//! - Navigations only reach sites in the allowed list (see [`Builder::with_allowed_origins`]).
//! - `file:` loads from web content, and `file:` loads of remote (UNC) paths, are refused by a
//!   patched `servo-net` (see `vendor/servo-net`).
//! - Only the top document of a view can send IPC messages, and only with that view's token.
//!   Frames get no `window.ipc`.
//!
//! # Controls
//!
//! Alerts and confirms are native message boxes. `<select>` and context menus are native popup
//! menus. The file picker is the system open dialog. `prompt()` is not supported: the page
//! receives `null`. Dialogs are modal and open after Servo's callback returns.

#![warn(missing_docs)]

mod assets;
mod controls;
mod input;
mod policy;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use euclid::Scale;
use servo::profile_traits::mem::MemoryReportResult;
use servo::protocol_handler::ProtocolRegistry;
use servo::{
    ConsoleLogLevel, EmbedderControl, EmbedderControlId, EventLoopWaker, NavigationRequest, Opts,
    Preferences, RenderingContext, Servo, ServoBuilder, SimpleDialog, UserContentManager,
    UserScript, WebViewBuilder as EngineViewBuilder, WebViewDelegate, WindowRenderingContext,
};
use servo_base::generic_channel::GenericCallback;
pub use url::Url;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::WindowEvent;
use winit::raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use winit::window::Window;

use policy::ConsoleMessage;

type MessageHandler = Box<dyn Fn(&str, &Page)>;

/// Must run before anything else in `main`. In a Servo content process (multiprocess mode)
/// this does that process's work and never returns.
pub fn init_process() {
    trace("main");
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .expect("crypto provider");
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() == Some("--content-process") {
        servo::run_content_process(args.next().expect("content process token"));
        std::process::exit(0);
    }
}

/// Prints how long after launch each step finished, when VITRELLA_TRACE is set.
pub fn trace(step: &str) {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let start = START.get_or_init(std::time::Instant::now);
    if std::env::var_os("VITRELLA_TRACE").is_some() {
        eprintln!("trace {step} {}", start.elapsed().as_millis());
    }
}

/// Puts this process in a job that Windows tears down when it exits, however it exits, so
/// content processes cannot outlive it. Anything else the app spawns afterwards is in the job too.
#[cfg(windows)]
fn end_children_with_this_process() {
    use std::ffi::c_void;

    // JOBOBJECT_EXTENDED_LIMIT_INFORMATION; only `limit_flags` is set.
    #[repr(C)]
    #[derive(Default)]
    struct Limits {
        per_process_user_time: i64,
        per_job_user_time: i64,
        limit_flags: u32,
        working_set: [usize; 2],
        active_processes: u32,
        affinity: usize,
        priority_and_scheduling: [u32; 2],
        io_counters: [u64; 6],
        memory_limits: [usize; 4],
    }
    const EXTENDED_LIMIT_INFORMATION: i32 = 9;
    const KILL_ON_JOB_CLOSE: u32 = 0x2000;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(job: *mut c_void, class: i32, info: *const c_void, len: u32) -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
        fn GetCurrentProcess() -> *mut c_void;
    }

    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        let limits = Limits { limit_flags: KILL_ON_JOB_CLOSE, ..Limits::default() };
        // The handle is never closed on purpose: process exit closes it and ends the job.
        let ok = !job.is_null()
            && SetInformationJobObject(
                job,
                EXTENDED_LIMIT_INFORMATION,
                (&raw const limits).cast(),
                size_of::<Limits>() as u32,
            ) != 0
            && AssignProcessToJobObject(job, GetCurrentProcess()) != 0;
        if !ok {
            eprintln!("content processes may outlive the app: {}", std::io::Error::last_os_error());
        }
    });
}

/// The page as seen from inside an IPC handler.
pub struct Page(servo::WebView);

impl Page {
    /// Runs `script` in the top document.
    pub fn evaluate_script(&self, script: &str) {
        self.0.evaluate_javascript(script, |_| {});
    }

    /// The URL of the top document, if it has one yet.
    pub fn url(&self) -> Option<Url> {
        self.0.url()
    }
}

/// Configures and builds a [`WebView`].
pub struct Builder {
    url: Url,
    scripts: Vec<String>,
    allowed_origins: Option<Vec<String>>,
    on_message: Option<MessageHandler>,
    on_title: Option<Box<dyn Fn(&str)>>,
    asset_dirs: Vec<(String, PathBuf)>,
    multiprocess: bool,
}

impl Builder {
    /// Starts a view that loads `url` first.
    pub fn new(url: Url) -> Self {
        Self {
            url,
            scripts: Vec::new(),
            allowed_origins: None,
            on_message: None,
            on_title: None,
            asset_dirs: Vec::new(),
            multiprocess: false,
        }
    }

    /// Script run in every frame before the page's own scripts.
    pub fn with_initialization_script(mut self, script: impl Into<String>) -> Self {
        self.scripts.push(script.into());
        self
    }

    /// Sites the view may navigate to and send IPC from, as `scheme://host[:port]`.
    ///
    /// Without this call, only the site of the first URL is allowed. `about:` URLs are always
    /// allowed. Other navigations are denied, and IPC from a page outside the list is ignored.
    pub fn with_allowed_origins<I, S>(mut self, origins: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.allowed_origins = Some(origins.into_iter().map(Into::into).collect());
        self
    }

    /// Called for each `window.ipc.postMessage(text)` from the top document of the view.
    pub fn with_ipc_handler(mut self, handler: impl Fn(&str, &Page) + 'static) -> Self {
        self.on_message = Some(Box::new(handler));
        self
    }

    /// Called when the page title changes.
    pub fn with_document_title_changed_handler(mut self, handler: impl Fn(&str) + 'static) -> Self {
        self.on_title = Some(Box::new(handler));
        self
    }

    /// Serves the files in `dir` under `scheme`, for example `app://localhost/index.html`.
    ///
    /// The scheme must be lowercase and not one of `http`, `https`, `about` or `chrome`.
    /// [`Builder::build`] panics if the scheme is refused. Files outside `dir` are not served.
    pub fn with_asset_dir(mut self, scheme: impl Into<String>, dir: impl Into<PathBuf>) -> Self {
        self.asset_dirs.push((scheme.into(), dir.into()));
        self
    }

    /// Run page scripts in a separate process, so a crash there does not take the app down.
    /// Servo has no sandbox on Windows, so this is not a security boundary.
    pub fn with_multiprocess(mut self, on: bool) -> Self {
        self.multiprocess = on;
        self
    }

    /// `waker` is called from other threads; it must make the event loop call [`WebView::pump`].
    pub fn build(self, window: Arc<Window>, waker: impl Fn() + Send + Sync + 'static) -> WebView {
        let context = Rc::new(
            WindowRenderingContext::new(
                window.display_handle().expect("display handle"),
                window.window_handle().expect("window handle"),
                window.inner_size(),
            )
            .expect("rendering context"),
        );
        context.make_current().expect("make current");
        trace("gl_context");
        #[cfg(windows)]
        if self.multiprocess {
            end_children_with_this_process();
        }

        let mut protocols = ProtocolRegistry::default();
        for (scheme, dir) in self.asset_dirs {
            protocols
                .register(&scheme, assets::AssetProtocol::new(dir))
                .unwrap_or_else(|error| panic!("cannot serve the {scheme} scheme: {error:?}"));
        }
        let servo = ServoBuilder::default()
            .opts(Opts { multiprocess: self.multiprocess, ..Opts::default() })
            .preferences(preferences())
            .protocol_registry(protocols)
            .event_loop_waker(Box::new(Waker(Arc::new(waker))))
            .build();
        trace("engine");

        let token = policy::new_token();
        let policy = Rc::new(Policy {
            allowed: self.allowed_origins.unwrap_or_else(|| vec![policy::site_of(&self.url)]),
            token: token.clone(),
            on_message: self.on_message,
        });
        let shared = Rc::new(Shared { queue: RefCell::new(VecDeque::new()) });
        let delegate = Rc::new(Delegate {
            window: window.clone(),
            policy,
            on_title: self.on_title,
            shared: shared.clone(),
            input_method: Cell::new(None),
        });

        let scripts = Rc::new(UserContentManager::new(&servo));
        let mut all = vec![ipc_script(&token)];
        if std::env::var_os("VITRELLA_NOSVGFIX").is_none() {
            all.push(include_str!("svg_styles.js").to_owned());
        }
        all.extend(self.scripts);
        for script in all {
            scripts.add_script(Rc::new(UserScript::new(script, None)));
        }
        let view = EngineViewBuilder::new(&servo, context.clone())
            .user_content_manager(scripts)
            .hidpi_scale_factor(Scale::new(window.scale_factor() as f32))
            .url(self.url)
            .delegate(delegate)
            .build();
        trace("webview");
        WebView {
            view,
            servo,
            context,
            window,
            shared,
            input: input::Input::default(),
            painted: Cell::new(false),
        }
    }
}

/// The script that gives the top document `window.ipc.postMessage`.
///
/// `emit` is captured before any page script runs, so a page that replaces `console.debug`
/// cannot read the token from the messages it sends.
fn ipc_script(token: &str) -> String {
    format!(
        "(() => {{ const emit = console.debug.bind(console); \
         if (window.top !== window) return; \
         window.ipc = {{ postMessage: m => emit('\\u0001ipc:{token}:' + m) }}; }})();"
    )
}

/// A native view of one web page in one window.
///
/// Dropping it ends the page. Dropping the last view also shuts the engine down, which waits for
/// Servo to finish, so drop views before the window and before exiting.
pub struct WebView {
    // Field order is drop order: the view goes before the engine, the engine before its context.
    view: servo::WebView,
    servo: Servo,
    context: Rc<WindowRenderingContext>,
    window: Arc<Window>,
    shared: Rc<Shared>,
    input: input::Input,
    painted: Cell<bool>,
}

impl WebView {
    /// Lets the engine make progress, then opens any dialogs or menus it asked for.
    pub fn pump(&self) {
        self.servo.spin_event_loop();
        self.run_pending_controls();
    }

    /// Loads `url` in this view.
    pub fn load_url(&self, url: Url) {
        self.view.load(url);
    }

    /// Runs `script` in the top document.
    pub fn evaluate_script(&self, script: &str) {
        self.view.evaluate_javascript(script, |_| {});
    }

    /// Asks the engine what its memory is holding. `done` gets (report path, bytes) pairs and
    /// runs on another thread, once pages have answered.
    pub fn memory_report(&self, done: impl Fn(Vec<(String, usize)>) + Send + 'static) {
        let callback = GenericCallback::new(move |result: Result<MemoryReportResult, _>| {
            if let Ok(result) = result {
                let reports = result.results.into_iter().flat_map(|process| process.reports);
                done(reports.map(|report| (report.path.join("/"), report.size)).collect());
            }
        })
        .expect("memory report callback");
        self.servo.create_memory_report(callback);
    }

    /// Paints, resizes and forwards input. Closing the window is left to the application.
    pub fn handle_window_event(&self, event: &WindowEvent) {
        self.pump();
        match event {
            WindowEvent::Resized(size) => self.view.resize(*size),
            WindowEvent::Focused(focused) => self.view.set_focused(*focused),
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.view.set_hidpi_scale_factor(Scale::new(*scale_factor as f32));
            },
            WindowEvent::RedrawRequested => {
                self.view.paint();
                self.context.present();
                if !self.painted.replace(true) {
                    trace("frame");
                }
            },
            other => self.input.forward(other, &self.view),
        }
    }

    fn run_pending_controls(&self) {
        // Pop before running: a dialog can make the event loop re-enter this view.
        loop {
            let next = self.shared.queue.borrow_mut().pop_front();
            let Some(control) = next else { break };
            self.run_control(control);
        }
    }

    fn run_control(&self, control: EmbedderControl) {
        let site = self.view.url().map_or_else(|| "this page".to_owned(), |url| policy::site_of(&url));
        let window = &*self.window;
        match control {
            EmbedderControl::SimpleDialog(SimpleDialog::Alert(dialog)) => {
                controls::alert(window, &site, dialog.message());
                dialog.confirm();
            },
            EmbedderControl::SimpleDialog(SimpleDialog::Confirm(dialog)) => {
                if controls::confirm(window, &site, dialog.message()) {
                    dialog.confirm();
                } else {
                    dialog.dismiss();
                }
            },
            EmbedderControl::SimpleDialog(SimpleDialog::Prompt(dialog)) => {
                eprintln!("prompt() from {site} is not supported; the page gets null");
                dialog.dismiss();
            },
            EmbedderControl::SelectElement(mut select) => {
                let position = select.position();
                let chosen = controls::choose_option(
                    window,
                    (position.min.x, position.max.y),
                    select.options(),
                );
                match chosen {
                    Some(id) => {
                        select.select(vec![id]);
                        select.submit();
                    },
                    None => drop(select),
                }
            },
            EmbedderControl::FilePicker(mut picker) => {
                let paths = controls::pick_files(
                    window,
                    picker.filter_patterns(),
                    picker.allow_select_multiple(),
                    picker.select_directory(),
                );
                match paths {
                    Some(paths) => {
                        picker.select(&paths);
                        picker.submit();
                    },
                    None => picker.dismiss(),
                }
            },
            EmbedderControl::ContextMenu(menu) => {
                let position = menu.position();
                let chosen = controls::choose_action(
                    window,
                    (position.min.x, position.max.y),
                    menu.items(),
                );
                match chosen {
                    Some(action) => menu.select(action),
                    None => menu.dismiss(),
                }
            },
            // Colour pickers are not offered yet; dropping the control tells the page it was closed.
            EmbedderControl::ColorPicker(picker) => drop(picker),
            // Tooltips are not drawn by the host.
            EmbedderControl::Tooltip(_) | EmbedderControl::InputMethod(_) => {},
        }
    }
}

/// Per-view state that the delegate and the view both need.
struct Shared {
    /// Controls that need a modal native UI. They run after the engine callback returns.
    queue: RefCell<VecDeque<EmbedderControl>>,
}

/// What the view allows, shared by the delegate and the IPC path.
struct Policy {
    allowed: Vec<String>,
    token: String,
    on_message: Option<MessageHandler>,
}

struct Delegate {
    window: Arc<Window>,
    policy: Rc<Policy>,
    on_title: Option<Box<dyn Fn(&str)>>,
    shared: Rc<Shared>,
    input_method: Cell<Option<EmbedderControlId>>,
}

impl WebViewDelegate for Delegate {
    fn notify_new_frame_ready(&self, _: servo::WebView) {
        self.window.request_redraw();
    }

    fn notify_page_title_changed(&self, _: servo::WebView, title: Option<String>) {
        if let (Some(handler), Some(title)) = (&self.on_title, title) {
            handler(&title);
        }
    }

    fn request_navigation(&self, _: servo::WebView, request: NavigationRequest) {
        if policy::navigation_allowed(&self.policy.allowed, &request.url) {
            return;
        }
        eprintln!("blocked navigation to {}", request.url);
        request.deny();
    }

    fn show_embedder_control(&self, _: servo::WebView, control: EmbedderControl) {
        match control {
            EmbedderControl::InputMethod(input) => {
                // Anchor the IME candidate window under the field being edited.
                let position = input.position();
                self.window.set_ime_allowed(true);
                self.window.set_ime_cursor_area(
                    PhysicalPosition::new(position.min.x, position.max.y),
                    PhysicalSize::new(1u32, 1u32),
                );
                self.input_method.set(Some(input.id()));
            },
            EmbedderControl::Tooltip(_) => {},
            other => {
                self.shared.queue.borrow_mut().push_back(other);
                // A redraw makes the loop call pump(), which opens the queued control even when
                // no input arrives.
                self.window.request_redraw();
            },
        }
    }

    fn hide_embedder_control(&self, _: servo::WebView, id: EmbedderControlId) {
        if self.input_method.get() == Some(id) {
            self.input_method.set(None);
            self.window.set_ime_allowed(false);
        }
        // Dropping a queued control answers it with its default, as if the user cancelled.
        self.shared.queue.borrow_mut().retain(|control| control.id() != id);
    }

    fn show_console_message(&self, view: servo::WebView, level: ConsoleLogLevel, message: String) {
        match policy::parse_console(&message, &self.policy.token) {
            ConsoleMessage::Ipc(text) => {
                let allowed = view
                    .url()
                    .is_some_and(|url| policy::navigation_allowed(&self.policy.allowed, &url));
                match (&self.policy.on_message, allowed) {
                    (Some(handler), true) => handler(text, &Page(view)),
                    (_, false) => eprintln!("ignored IPC from a page that is not allowed"),
                    (None, true) => {},
                }
            },
            ConsoleMessage::Rejected => eprintln!("ignored IPC without this view's token"),
            ConsoleMessage::Other => eprintln!("console {level:?}: {message}"),
        }
    }
}

#[derive(Clone)]
struct Waker(Arc<dyn Fn() + Send + Sync>);

impl EventLoopWaker for Waker {
    fn clone_box(&self) -> Box<dyn EventLoopWaker> {
        Box::new(self.clone())
    }

    fn wake(&self) {
        (self.0)()
    }
}

/// Smaller pools and caches than Servo's defaults. Set VITRELLA_STOCK=1 to compare.
///
/// The async clipboard API stays off in every mode. Pages cannot read the clipboard on a timer.
fn preferences() -> Preferences {
    let mut prefs = Preferences::default();
    prefs.dom_async_clipboard_enabled = false;
    if std::env::var_os("VITRELLA_STOCK").is_none() {
        prefs.layout_threads = 1;
        prefs.thread_pool_workers_max = 1;
        prefs.thread_pool_fallback_workers = 1;
        prefs.thread_pool_async_runtime_workers_max = 2;
        prefs.thread_pool_canvas_workers = 1;
        prefs.thread_pool_webrender_workers_max = 1;
        prefs.network_http_cache_size = 64; // entries, default 5000
        prefs.session_history_max_length = 2;
    }
    prefs
}
