//! Linux shell: GTK 3 + WebKitGTK + the Soli native bridge.
//!
//! With a `server` next to this program (a `soli desktop build` artifact), the
//! shell starts it, waits for its launch URL and stops it on exit. Without one,
//! the window loads `START_URL`.

use std::cell::{Cell, RefCell};
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use gtk::gio::{self, prelude::*};
use gtk::glib::{self, ControlFlow, Propagation};
use gtk::prelude::*;
use gtk::{gdk, Application, ApplicationWindow};
use serde_json::{json, Value};
use webkit2gtk::{PrintOperationExt, SettingsExt, *};

const APP_NAME: &str = "{{APP_NAME}}";
const APP_ID: &str = "{{PACKAGE_ID}}";
const START_URL: &str = "{{START_URL}}";

/// The host half of the contract in `/__soli/native.js`. Calls arrive as
/// {id, method, args} and are answered with {id, ok, value | error}.
const BRIDGE: &str = r#"
document.documentElement.setAttribute("data-soli-native", "linux");
window.soli = window.soli || {};
window.soli.native = {
  platform: "linux",
  capabilities: ["notify", "camera", "geolocation", "keep_awake", "print", "clipboard"],
  notify: function (json) { window.webkit.messageHandlers.soliNative.postMessage(json); },
  call: function (json) { window.webkit.messageHandlers.soliNativeCall.postMessage(json); }
};
"#;

/// `build.sh --frameless`: no title bar, the page fills the window.
const FRAMELESS: bool = option_env!("SOLI_FRAMELESS").is_some();

const FRAMELESS_SCRIPT: &str = r#"
(function () {
  // Without a title bar the page moves the window: by an element marked
  // data-soli-drag, or by the top 28 pixels. A control there stays a control.
  var controls = "a,button,input,select,textarea,label,summary,[role=button],[role=link]," +
    "[role=tab],[role=menuitem],[onclick],[contenteditable],[data-soli-no-drag]";
  document.documentElement.setAttribute("data-soli-frameless", "linux");
  document.addEventListener("mousedown", function (event) {
    var target = event.target;
    if (event.button !== 0 || !target.closest || target.closest(controls)) return;
    if (event.clientY > 28 && !target.closest("[data-soli-drag]")) return;
    event.preventDefault();
    window.webkit.messageHandlers.soliDrag.postMessage(event.detail);
  });
})();
"#;

struct Shell {
    app: Application,
    window: ApplicationWindow,
    web: WebView,
    /// The root of the app. Unset until an embedded server gave its address.
    home: RefCell<Option<glib::Uri>>,
    /// The first page is there: a deep link has somewhere to go.
    loaded: Cell<bool>,
    pending: RefCell<Option<String>>,
    awake: Cell<Option<u32>>,
}

fn main() -> glib::ExitCode {
    let app = Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();
    let shell: Rc<RefCell<Option<Rc<Shell>>>> = Rc::default();
    let server: Rc<RefCell<Option<Child>>> = Rc::default();

    // A second launch lands here too, in the first process: that is how a
    // link opened while the app runs reaches it.
    let (window, child) = (shell.clone(), server.clone());
    app.connect_command_line(move |app, command| {
        let link = command.arguments().get(1).and_then(|a| a.to_str().map(str::to_string));
        let existing = window.borrow().clone();
        let shell = existing.unwrap_or_else(|| {
            let shell = Shell::new(app);
            *window.borrow_mut() = Some(shell.clone());
            shell.start(&child);
            shell
        });
        shell.open(link.as_deref().and_then(path_of).as_deref());
        0
    });

    // SIGTERM and SIGINT leave through the same door as closing the window.
    for signal in [libc::SIGTERM, libc::SIGINT] {
        let app = app.clone();
        glib::unix_signal_add_local(signal, move || {
            app.quit();
            ControlFlow::Break
        });
    }

    let code = app.run();
    if let Some(child) = server.borrow_mut().take() {
        stop(child);
    }
    code
}

/// `scheme://pings/3` and `/pings/3` both open `/pings/3`.
fn path_of(link: &str) -> Option<String> {
    if link.starts_with('/') {
        return Some(link.to_string());
    }
    let (_, rest) = link.split_once("://")?;
    Some(format!("/{}", rest.trim_start_matches('/')))
}

/// SIGTERM, then a wait: the server closes its database and removes the
/// decrypted application on the way out.
fn stop(mut child: Child) {
    // SAFETY: a plain kill(2); the child is ours and has not been waited for.
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Where the pointer is on the screen, while its first button is down.
fn pointer() -> Option<(i32, i32)> {
    let display = gdk::Display::default()?;
    let device = display.default_seat()?.pointer()?;
    let (_, x, y) = device.position();
    Some((x, y))
}

fn bundled_server() -> Option<PathBuf> {
    let server = std::env::current_exe().ok()?.with_file_name("server");
    server.is_file().then_some(server)
}

/// Start the server; its output comes back line by line.
fn spawn(binary: &PathBuf) -> std::io::Result<(Child, Receiver<String>)> {
    let mut child = Command::new(binary)
        // This app is the window. The launch URL is printed all the same, and
        // it is the only one that works: it carries a single-use token.
        .env("SOLI_DESKTOP_NO_WINDOW", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let (sender, receiver) = channel();
    // Read for as long as the server runs: a full pipe would block it.
    if let Some(stdout) = child.stdout.take() {
        let sender = sender.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                // ignored: the window is gone, nobody reads the log any more
                let _ = sender.send(line);
            }
        });
    }
    if let Some(stderr) = child.stderr.take() {
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                // ignored: the window is gone, nobody reads the log any more
                let _ = sender.send(line);
            }
        });
    }
    Ok((child, receiver))
}

impl Shell {
    fn new(app: &Application) -> Rc<Shell> {
        // Cookies and local storage outlive the window: people stay signed in.
        let data = glib::user_data_dir().join(APP_ID).join("webview");
        let cache = glib::user_cache_dir().join(APP_ID).join("webview");
        let manager = WebsiteDataManager::builder()
            .base_data_directory(data.to_string_lossy().as_ref())
            .base_cache_directory(cache.to_string_lossy().as_ref())
            .build();
        let context = WebContext::with_website_data_manager(&manager);
        if let Some(cookies) = context.cookie_manager() {
            // ignored: without the folder the cookies last one session
            let _ = std::fs::create_dir_all(&data);
            cookies.set_persistent_storage(
                &data.join("cookies.sqlite").to_string_lossy(),
                CookiePersistentStorage::Sqlite,
            );
        }

        let content = UserContentManager::new();
        for script in [BRIDGE, FRAMELESS_SCRIPT].iter().take(1 + FRAMELESS as usize) {
            content.add_script(&UserScript::new(
                script,
                UserContentInjectedFrames::TopFrame,
                UserScriptInjectionTime::Start,
                &[],
                &[],
            ));
        }

        let web = WebView::builder()
            .web_context(&context)
            .user_content_manager(&content)
            .build();
        if let Some(settings) = WebViewExt::settings(&web) {
            // Right-click, Inspect Element.
            settings.set_enable_developer_extras(true);
            settings.set_enable_media_stream(true);
        }

        let window = ApplicationWindow::builder()
            .application(app)
            .title(APP_NAME)
            .default_width(1280)
            .default_height(860)
            .icon_name(APP_ID)
            .decorated(!FRAMELESS)
            .child(&web)
            .build();

        let shell = Rc::new(Shell {
            app: app.clone(),
            window,
            web,
            home: RefCell::default(),
            loaded: Cell::new(false),
            pending: RefCell::default(),
            awake: Cell::default(),
        });
        shell.connect_bridge(&content);
        shell.connect_navigation(&context);
        shell.connect_keys();
        shell.window.show_all();
        shell
    }

    /// Load the deployed app, or start the embedded server and load that.
    fn start(self: &Rc<Self>, server: &Rc<RefCell<Option<Child>>>) {
        let Some(binary) = bundled_server() else {
            self.set_home(START_URL);
            self.web.load_uri(START_URL);
            return;
        };
        let lines = match spawn(&binary) {
            Ok((child, lines)) => {
                *server.borrow_mut() = Some(child);
                lines
            }
            Err(e) => return self.fatal(&format!("The server could not start: {e}")),
        };

        let shell = self.clone();
        let started = Instant::now();
        let mut log: Vec<String> = Vec::new();
        let mut ready = false;
        glib::timeout_add_local(Duration::from_millis(50), move || {
            loop {
                match lines.try_recv() {
                    Ok(line) => {
                        let text = line.trim();
                        if !ready && text.starts_with("http://127.0.0.1:") {
                            ready = true;
                            shell.set_home(text);
                            shell.web.load_uri(text);
                        }
                        log.push(line);
                        if log.len() > 60 {
                            log.remove(0);
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        shell.fatal(&format!("The server stopped.\n\n{}", log.join("\n")));
                        return ControlFlow::Break;
                    }
                }
            }
            if !ready && started.elapsed() > Duration::from_secs(90) {
                shell.fatal(&format!(
                    "The server gave no address within 90 seconds.\n\n{}",
                    log.join("\n")
                ));
                return ControlFlow::Break;
            }
            ControlFlow::Continue
        });
    }

    // -- Origins ------------------------------------------------------------

    fn set_home(&self, url: &str) {
        *self.home.borrow_mut() = glib::Uri::parse(url, glib::UriFlags::NONE).ok();
    }

    /// Whether `url` is on the app's own origin. The bridge answers nothing
    /// else: the window can end up on a page that is not yours.
    fn is_home(&self, url: &str) -> bool {
        fn origin(uri: &glib::Uri) -> (String, Option<String>, i32) {
            let scheme = uri.scheme().to_string();
            let port = match (uri.port(), scheme.as_str()) {
                (-1, "https") => 443,
                (-1, _) => 80,
                (port, _) => port,
            };
            (scheme, uri.host().map(|h| h.to_lowercase()), port)
        }
        let uri = glib::Uri::parse(url, glib::UriFlags::NONE);
        match (uri, self.home.borrow().as_ref()) {
            (Ok(uri), Some(home)) => origin(&uri) == origin(home),
            _ => false,
        }
    }

    /// Bring the window forward, on `path` when it is one of the app's.
    fn open(&self, path: Option<&str>) {
        self.window.present();
        let Some(path) = path else { return };
        if !self.loaded.get() {
            *self.pending.borrow_mut() = Some(path.to_string());
            return;
        }
        let url = self
            .home
            .borrow()
            .as_ref()
            .and_then(|home| home.parse_relative(path, glib::UriFlags::NONE).ok())
            .map(|uri| uri.to_str().to_string());
        if let Some(url) = url.filter(|url| self.is_home(url)) {
            self.web.load_uri(&url);
        }
    }

    // -- Native bridge ------------------------------------------------------

    fn connect_bridge(self: &Rc<Self>, content: &UserContentManager) {
        let shell = self.clone();
        content.connect_script_message_received(Some("soliNative"), move |_, message| {
            if let Some(payload) = shell.message(message) {
                shell.notify(&payload);
            }
        });
        let shell = self.clone();
        content.connect_script_message_received(Some("soliNativeCall"), move |_, message| {
            if let Some(payload) = shell.message(message) {
                shell.answer(&payload);
            }
        });
        content.register_script_message_handler("soliNative");
        content.register_script_message_handler("soliNativeCall");

        // On any page: a window that cannot be moved would be stuck.
        if FRAMELESS {
            let window = self.window.clone();
            content.connect_script_message_received(Some("soliDrag"), move |_, message| {
                let twice = message.js_value().is_some_and(|clicks| clicks.to_string() == "2");
                if twice && window.is_maximized() {
                    window.unmaximize();
                } else if twice {
                    window.maximize();
                } else if let Some((x, y)) = pointer() {
                    window.begin_move_drag(1, x, y, gtk::current_event_time());
                }
            });
            content.register_script_message_handler("soliDrag");
        }

        // Clicking a notification follows its URL.
        let action = gio::SimpleAction::new("open", Some(glib::VariantTy::STRING));
        let shell = self.clone();
        action.connect_activate(move |_, path| {
            shell.open(path.and_then(|p| p.str()).filter(|p| !p.is_empty()));
        });
        self.app.add_action(&action);
    }

    fn message(&self, message: &JavascriptResult) -> Option<Value> {
        let page = self.web.uri()?;
        if !self.is_home(&page) {
            return None;
        }
        serde_json::from_str(&message.js_value()?.to_string()).ok()
    }

    fn notify(&self, payload: &Value) {
        let text = |key: &str| payload[key].as_str();
        let notification = gio::Notification::new(text("title").unwrap_or(APP_NAME));
        notification.set_body(text("body"));
        notification.set_default_action_and_target_value(
            "app.open",
            Some(&text("url").unwrap_or("").to_variant()),
        );
        // The same tag replaces the notification already on screen.
        self.app.send_notification(text("tag"), &notification);
    }

    /// Every path answers once: the page is waiting on a promise.
    fn answer(&self, request: &Value) {
        let args = &request["args"];
        let result = match request["method"].as_str().unwrap_or("") {
            "keep_awake" => {
                self.keep_awake(args["on"].as_bool().unwrap_or(true));
                Ok(())
            }
            "print" => {
                PrintOperation::new(&self.web).run_dialog(Some(&self.window));
                Ok(())
            }
            "clipboard" => {
                gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD)
                    .set_text(args["text"].as_str().unwrap_or(""));
                Ok(())
            }
            method => Err(format!("'{method}' is not available on Linux")),
        };
        let id = &request["id"];
        let reply = match result {
            Ok(()) => json!({"id": id, "ok": true, "value": true}),
            Err(error) => json!({"id": id, "ok": false, "error": error}),
        };
        let script = format!("window.__soliNativeReply && window.__soliNativeReply({reply})");
        self.web
            .evaluate_javascript(&script, None, None, gio::Cancellable::NONE, |_| {});
    }

    fn keep_awake(&self, on: bool) {
        match (on, self.awake.get()) {
            (true, None) => {
                let cookie = self.app.inhibit(
                    Some(&self.window),
                    gtk::ApplicationInhibitFlags::IDLE,
                    Some("The page asked to keep the screen on"),
                );
                self.awake.set((cookie != 0).then_some(cookie));
            }
            (false, Some(cookie)) => {
                self.app.uninhibit(cookie);
                self.awake.set(None);
            }
            _ => {}
        }
    }

    // -- Navigation ---------------------------------------------------------

    fn connect_navigation(self: &Rc<Self>, context: &WebContext) {
        let window = self.window.clone();
        self.web.connect_title_notify(move |web| {
            let title = web.title().filter(|t| !t.is_empty());
            window.set_title(title.as_deref().unwrap_or(APP_NAME));
        });

        let shell = self.clone();
        self.web.connect_load_changed(move |_, event| {
            if event == LoadEvent::Finished && shell.home.borrow().is_some() {
                shell.loaded.set(true);
                let pending = shell.pending.borrow_mut().take();
                if let Some(path) = pending {
                    shell.open(Some(&path));
                }
            }
        });

        self.web.connect_web_process_terminated(|web, _| web.reload());

        // target="_blank" and window.open: the app's own pages stay in this
        // window, the others go to the browser.
        let shell = self.clone();
        self.web.connect_decide_policy(move |web, decision, kind| {
            if kind == PolicyDecisionType::Response {
                let Some(response) = decision.downcast_ref::<ResponsePolicyDecision>() else {
                    return false;
                };
                if response.is_mime_type_supported() {
                    return false;
                }
                decision.download();
                return true;
            }
            let Some(url) = decision
                .downcast_ref::<NavigationPolicyDecision>()
                .and_then(|d| d.navigation_action())
                .and_then(|action| action.request())
                .and_then(|request| request.uri())
            else {
                return false;
            };
            let outside = url.starts_with("mailto:") || url.starts_with("tel:");
            if kind == PolicyDecisionType::NewWindowAction && shell.is_home(&url) {
                web.load_uri(&url);
            } else if outside
                || (kind == PolicyDecisionType::NewWindowAction
                    && (url.starts_with("https://") || url.starts_with("http://")))
            {
                if let Err(e) =
                    gio::AppInfo::launch_default_for_uri(&url, gio::AppLaunchContext::NONE)
                {
                    eprintln!("{url}: {e}");
                }
            } else {
                return false;
            }
            decision.ignore();
            true
        });

        // Camera, microphone and position: for the app's own pages, and the
        // person is asked. Anything else keeps WebKit's default, a refusal.
        let shell = self.clone();
        self.web.connect_permission_request(move |web, request| {
            let what = if let Some(media) = request.downcast_ref::<UserMediaPermissionRequest>() {
                match (media.is_for_video_device(), media.is_for_audio_device()) {
                    (true, true) => "your camera and microphone",
                    (true, false) => "your camera",
                    _ => "your microphone",
                }
            } else if request.is::<GeolocationPermissionRequest>() {
                "your position"
            } else {
                return false;
            };
            let ours = web.uri().is_some_and(|page| shell.is_home(&page));
            if ours && shell.ask(&format!("Let {APP_NAME} use {what}?")) {
                request.allow();
            } else {
                request.deny();
            }
            true
        });

        let window = self.window.clone();
        context.connect_download_started(move |_, download| {
            let window = window.clone();
            download.connect_decide_destination(move |download, name| {
                let dialog = gtk::FileChooserNative::new(
                    None,
                    Some(&window),
                    gtk::FileChooserAction::Save,
                    None,
                    None,
                );
                dialog.set_do_overwrite_confirmation(true);
                dialog.set_current_name(name);
                let answer = dialog.run();
                match dialog.uri().filter(|_| answer == gtk::ResponseType::Accept) {
                    Some(uri) => {
                        download.set_allow_overwrite(true);
                        download.set_destination(&uri);
                    }
                    None => download.cancel(),
                }
                true
            });
        });
    }

    fn connect_keys(self: &Rc<Self>) {
        let shell = self.clone();
        self.window.connect_key_press_event(move |window, event| {
            use gdk::keys::constants as key;
            let pressed = event.keyval();
            let control = event.state().contains(gdk::ModifierType::CONTROL_MASK);
            let alt = event.state().contains(gdk::ModifierType::MOD1_MASK);
            if control && pressed == key::q {
                shell.app.quit();
            } else if pressed == key::F5 || (control && pressed == key::r) {
                shell.web.reload();
            } else if alt && pressed == key::Left {
                shell.web.go_back();
            } else if alt && pressed == key::Right {
                shell.web.go_forward();
            } else if pressed == key::F11 {
                let state = window.window().map(|w| w.state());
                if state.is_some_and(|s| s.contains(gdk::WindowState::FULLSCREEN)) {
                    window.unfullscreen();
                } else {
                    window.fullscreen();
                }
            } else {
                return Propagation::Proceed;
            }
            Propagation::Stop
        });
    }

    // -- Dialogs ------------------------------------------------------------

    fn dialog(&self, kind: gtk::MessageType, buttons: gtk::ButtonsType, text: &str) -> bool {
        let dialog = gtk::MessageDialog::new(
            Some(&self.window),
            gtk::DialogFlags::MODAL,
            kind,
            buttons,
            text,
        );
        let answer = dialog.run();
        // SAFETY: the dialog is ours, and nothing uses it after this line.
        unsafe { dialog.destroy() };
        answer == gtk::ResponseType::Yes
    }

    fn ask(&self, question: &str) -> bool {
        self.dialog(gtk::MessageType::Question, gtk::ButtonsType::YesNo, question)
    }

    fn fatal(&self, message: &str) {
        eprintln!("{message}");
        self.dialog(gtk::MessageType::Error, gtk::ButtonsType::Close, message);
        self.app.quit();
    }
}
