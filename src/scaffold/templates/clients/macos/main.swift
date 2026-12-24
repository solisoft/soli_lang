// macOS shell: AppKit + WKWebView + the Soli native bridge.
//
// With a `server` in the app's Resources (a `soli desktop build` artifact), the
// shell starts it, waits for its launch URL and stops it on quit. Without one,
// the window loads SoliStartURL from Info.plist.

import Cocoa
import LocalAuthentication
import UserNotifications
import WebKit

func infoString(_ key: String) -> String {
    Bundle.main.object(forInfoDictionaryKey: key) as? String ?? ""
}

let appName = infoString("CFBundleName")

/// The host half of the contract in `/__soli/native.js`. Calls arrive as
/// {id, method, args} and are answered with {id, ok, value | error}.
let bridgeScript = """
document.documentElement.setAttribute("data-soli-native", "macos");
window.soli = window.soli || {};
window.soli.native = {
  platform: "macos",
  capabilities: ["notify", "camera", "geolocation", "vibrate", "share",
                 "badge", "keep_awake", "print", "clipboard", "biometric"],
  notify: function (json) { window.webkit.messageHandlers.soliNative.postMessage(json); },
  call: function (json) { window.webkit.messageHandlers.soliNativeCall.postMessage(json); }
};
"""

/// `build.sh --frameless`, or SoliFrameless in Info.plist: no title bar, the page
/// fills the window and the three buttons float over its top left corner.
let frameless = Bundle.main.object(forInfoDictionaryKey: "SoliFrameless") as? Bool ?? false

let framelessScript = """
(function () {
  // Without a title bar the page moves the window: by an element marked
  // data-soli-drag, or by the top 28 pixels. A control there stays a control.
  var controls = "a,button,input,select,textarea,label,summary,[role=button],[role=link]," +
    "[role=tab],[role=menuitem],[onclick],[contenteditable],[data-soli-no-drag]";
  document.documentElement.setAttribute("data-soli-frameless", "macos");
  document.addEventListener("mousedown", function (event) {
    var target = event.target;
    if (event.button !== 0 || !target.closest || target.closest(controls)) return;
    if (event.clientY > 28 && !target.closest("[data-soli-drag]")) return;
    event.preventDefault();
    window.webkit.messageHandlers.soliDrag.postMessage(event.detail);
  });
})();
"""

// ---------------------------------------------------------------------------
// The embedded server
// ---------------------------------------------------------------------------

/// Runs the artifact and reports the URL it prints. All state is touched on the
/// main thread only.
final class ServerProcess {
    private let process = Process()
    private let output = Pipe()
    private var transcript = ""
    private var ready = false
    private var stopping = false

    var onReady: ((URL) -> Void)?
    /// The server never started, or stopped while the app was running.
    var onFailure: ((String) -> Void)?

    static var bundled: URL? { Bundle.main.url(forResource: "server", withExtension: nil) }

    func start(_ binary: URL) {
        process.executableURL = binary
        process.currentDirectoryURL = binary.deletingLastPathComponent()
        var environment = ProcessInfo.processInfo.environment
        // This app is the window. The launch URL is printed all the same, and it
        // is the only one that works: it carries a single-use token.
        environment["SOLI_DESKTOP_NO_WINDOW"] = "1"
        process.environment = environment
        process.standardOutput = output
        process.standardError = output

        // Read for as long as the server runs: a full pipe would block it.
        output.fileHandleForReading.readabilityHandler = { [weak self] handle in
            let chunk = handle.availableData
            if chunk.isEmpty {
                handle.readabilityHandler = nil
                return
            }
            DispatchQueue.main.async { self?.receive(chunk) }
        }
        process.terminationHandler = { [weak self] process in
            DispatchQueue.main.async {
                self?.fail("The server stopped (status \(process.terminationStatus)).")
            }
        }

        do {
            try process.run()
        } catch {
            fail("The server could not start: \(error.localizedDescription)")
            return
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 90) { [weak self] in
            guard let self, !self.ready else { return }
            self.fail("The server gave no address within 90 seconds.")
        }
    }

    private func receive(_ chunk: Data) {
        transcript = String((transcript + String(decoding: chunk, as: UTF8.self)).suffix(8000))
        guard !ready else { return }
        // Whole lines only: a chunk can end in the middle of the token.
        for line in transcript.components(separatedBy: "\n").dropLast() {
            let text = line.trimmingCharacters(in: .whitespacesAndNewlines)
            if text.hasPrefix("http://127.0.0.1:"), let url = URL(string: text) {
                ready = true
                onReady?(url)
                return
            }
        }
    }

    private func fail(_ message: String) {
        guard !stopping else { return }
        stopping = true
        if process.isRunning { process.terminate() }
        onFailure?("\(message)\n\n\(transcript)")
    }

    /// SIGTERM, then a wait: the server closes its database and removes the
    /// decrypted application on the way out.
    func stop() {
        stopping = true
        guard process.isRunning else { return }
        process.terminate()
        let deadline = Date().addingTimeInterval(5)
        while process.isRunning && Date() < deadline { usleep(50_000) }
    }
}

// ---------------------------------------------------------------------------
// The window
// ---------------------------------------------------------------------------

final class AppDelegate: NSObject, NSApplicationDelegate, WKNavigationDelegate, WKUIDelegate,
                         WKDownloadDelegate, WKScriptMessageHandler,
                         UNUserNotificationCenterDelegate {
    private var window: NSWindow!
    private var webView: WKWebView!
    private var spinner: NSProgressIndicator!
    private var titleObservation: NSKeyValueObservation?
    private var server: ServerProcess?
    /// The root of the app. Unset until an embedded server gave its address.
    private var home: URL?
    /// The first page is there: a deep link has somewhere to go.
    private var loaded = false
    private var pendingPath: String?
    private var awakeToken: NSObjectProtocol?

    func applicationWillFinishLaunching(_ notification: Notification) {
        // Registered this early so that a link that launches the app is not lost.
        NSAppleEventManager.shared().setEventHandler(
            self, andSelector: #selector(handleURLEvent(_:withReplyEvent:)),
            forEventClass: AEEventClass(kInternetEventClass),
            andEventID: AEEventID(kAEGetURL))
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        UNUserNotificationCenter.current().delegate = self
        buildMenu()
        buildWindow()

        if let binary = ServerProcess.bundled {
            let server = ServerProcess()
            server.onReady = { [weak self] url in
                self?.home = URL(string: "/", relativeTo: url)?.absoluteURL
                self?.webView.load(URLRequest(url: url))
            }
            server.onFailure = { [weak self] message in self?.showFatal(message) }
            self.server = server
            server.start(binary)
        } else if let url = URL(string: infoString("SoliStartURL")), url.host != nil {
            home = url
            webView.load(URLRequest(url: url))
        } else {
            showFatal("SoliStartURL in Info.plist is not a URL.")
        }
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ app: NSApplication) -> Bool { true }

    func applicationWillTerminate(_ notification: Notification) { server?.stop() }

    private func buildWindow() {
        let frame = NSRect(x: 0, y: 0, width: 1280, height: 860)
        window = NSWindow(contentRect: frame,
                          styleMask: [.titled, .closable, .miniaturizable, .resizable],
                          backing: .buffered, defer: false)
        window.title = appName
        if frameless {
            // Still .titled: a borderless window loses its buttons and its resizing.
            window.styleMask.insert(.fullSizeContentView)
            window.titlebarAppearsTransparent = true
            window.titleVisibility = .hidden
        }
        window.isReleasedWhenClosed = false
        window.minSize = NSSize(width: 480, height: 400)
        window.center()
        window.setFrameAutosaveName("main")

        let configuration = WKWebViewConfiguration()
        // Right-click, Inspect Element.
        configuration.preferences.setValue(true, forKey: "developerExtrasEnabled")
        let content = configuration.userContentController
        content.add(self, name: "soliNative")
        content.add(self, name: "soliNativeCall")
        content.addUserScript(WKUserScript(source: bridgeScript, injectionTime: .atDocumentStart,
                                           forMainFrameOnly: true))

        if frameless {
            content.add(self, name: "soliDrag")
            content.addUserScript(WKUserScript(source: framelessScript,
                                               injectionTime: .atDocumentStart,
                                               forMainFrameOnly: true))
        }

        webView = WKWebView(frame: frame, configuration: configuration)
        webView.navigationDelegate = self
        webView.uiDelegate = self
        webView.allowsBackForwardNavigationGestures = true
        titleObservation = webView.observe(\.title) { [weak self] view, _ in
            let title = view.title ?? ""
            self?.window.title = title.isEmpty ? appName : title
        }
        window.contentView = webView

        spinner = NSProgressIndicator(frame: NSRect(x: webView.bounds.midX - 16,
                                                    y: webView.bounds.midY - 16,
                                                    width: 32, height: 32))
        spinner.style = .spinning
        spinner.isDisplayedWhenStopped = false
        spinner.autoresizingMask = [.minXMargin, .maxXMargin, .minYMargin, .maxYMargin]
        spinner.startAnimation(nil)
        webView.addSubview(spinner)

        window.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
    }

    // MARK: Origins

    /// Whether this is the app's own origin. The bridge answers nothing else: the
    /// window can end up on a page that is not yours.
    private func isHome(scheme: String?, host: String?, port: Int?) -> Bool {
        guard let home, let scheme else { return false }
        func effective(_ port: Int?, _ scheme: String?) -> Int {
            if let port, port != 0 { return port }
            return scheme == "https" ? 443 : 80
        }
        return scheme == home.scheme && host == home.host
            && effective(port, scheme) == effective(home.port, home.scheme)
    }

    private func isHome(_ origin: WKSecurityOrigin) -> Bool {
        isHome(scheme: origin.protocol, host: origin.host, port: origin.port)
    }

    // MARK: Native bridge

    func userContentController(_ controller: WKUserContentController,
                               didReceive message: WKScriptMessage) {
        guard message.frameInfo.isMainFrame else { return }
        // On any page: a window that cannot be moved would be stuck.
        if message.name == "soliDrag" {
            dragWindow(clicks: message.body as? Int ?? 1)
            return
        }
        guard isHome(message.frameInfo.securityOrigin),
              let json = message.body as? String,
              let object = try? JSONSerialization.jsonObject(with: Data(json.utf8)),
              let payload = object as? [String: Any]
        else { return }
        if message.name == "soliNative" {
            showNotification(payload)
        } else {
            answer(payload)
        }
    }

    /// A double click does what the person chose for title bars.
    private func dragWindow(clicks: Int) {
        if clicks == 2 {
            switch UserDefaults.standard.string(forKey: "AppleActionOnDoubleClick") {
            case "Minimize": window.performMiniaturize(nil)
            case "None": break
            default: window.performZoom(nil)
            }
        } else if let event = NSApp.currentEvent, NSEvent.pressedMouseButtons & 1 == 1 {
            window.performDrag(with: event)
        }
    }

    /// Every path answers once: the page is waiting on a promise.
    private func answer(_ request: [String: Any]) {
        guard let id = request["id"] as? Int, let method = request["method"] as? String
        else { return }
        let args = request["args"] as? [String: Any] ?? [:]

        switch method {
        case "vibrate":
            NSHapticFeedbackManager.defaultPerformer.perform(.generic, performanceTime: .now)
            reply(id)
        case "badge":
            let count = args["count"] as? Int ?? 0
            NSApp.dockTile.badgeLabel = count > 0 ? String(count) : nil
            reply(id)
        case "clipboard":
            copy(args["text"] as? String ?? "")
            reply(id)
        case "keep_awake":
            keepAwake(args["on"] as? Bool ?? true)
            reply(id)
        case "print":
            printPage()
            reply(id)
        case "share":
            share(id, args)
        case "biometric":
            authenticate(id, reason: args["reason"] as? String ?? "confirm it is you")
        default:
            reply(id, error: "'\(method)' is not available on macOS")
        }
    }

    private func reply(_ id: Int, error: String? = nil) {
        var payload: [String: Any] = ["id": id, "ok": error == nil]
        if let error { payload["error"] = error } else { payload["value"] = true }
        // JSON.parse also takes an object in native.js, so the payload needs no
        // second round of quoting.
        guard let data = try? JSONSerialization.data(withJSONObject: payload) else { return }
        let script = "window.__soliNativeReply && window.__soliNativeReply("
            + String(decoding: data, as: UTF8.self) + ")"
        DispatchQueue.main.async { self.webView.evaluateJavaScript(script, completionHandler: nil) }
    }

    private func copy(_ text: String) {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
    }

    private func keepAwake(_ on: Bool) {
        if on, awakeToken == nil {
            awakeToken = ProcessInfo.processInfo.beginActivity(
                options: [.idleDisplaySleepDisabled, .userInitiated],
                reason: "The page asked to keep the screen on")
        } else if !on, let token = awakeToken {
            ProcessInfo.processInfo.endActivity(token)
            awakeToken = nil
        }
    }

    @objc private func printPage() {
        let operation = webView.printOperation(with: .shared)
        // Without a frame the operation prints blank pages.
        operation.view?.frame = webView.bounds
        operation.runModal(for: window, delegate: nil, didRun: nil, contextInfo: nil)
    }

    private func share(_ id: Int, _ args: [String: Any]) {
        var items: [Any] = []
        if let text = args["text"] as? String, !text.isEmpty { items.append(text) }
        if let link = args["url"] as? String, let url = URL(string: link, relativeTo: home) {
            items.append(url.absoluteURL)
        }
        guard !items.isEmpty else {
            reply(id, error: "nothing to share")
            return
        }
        let anchor = NSRect(x: webView.bounds.midX, y: webView.bounds.midY, width: 1, height: 1)
        NSSharingServicePicker(items: items).show(relativeTo: anchor, of: webView,
                                                  preferredEdge: .minY)
        reply(id)
    }

    /// Touch ID, a paired watch or the password: whatever this Mac has.
    private func authenticate(_ id: Int, reason: String) {
        LAContext().evaluatePolicy(.deviceOwnerAuthentication, localizedReason: reason) { ok, error in
            self.reply(id, error: ok ? nil : error?.localizedDescription ?? "cancelled")
        }
    }

    // MARK: Notifications

    private func showNotification(_ payload: [String: Any]) {
        let content = UNMutableNotificationContent()
        content.title = payload["title"] as? String ?? appName
        content.body = payload["body"] as? String ?? ""
        content.sound = .default
        if let url = payload["url"] as? String { content.userInfo = ["url": url] }
        // The same tag replaces the notification already on screen.
        let id = payload["tag"] as? String ?? UUID().uuidString
        let request = UNNotificationRequest(identifier: id, content: content, trigger: nil)

        let center = UNUserNotificationCenter.current()
        center.requestAuthorization(options: [.alert, .sound]) { granted, _ in
            if granted { center.add(request, withCompletionHandler: nil) }
        }
    }

    func userNotificationCenter(_ center: UNUserNotificationCenter,
                                willPresent notification: UNNotification,
                                withCompletionHandler completionHandler:
                                    @escaping (UNNotificationPresentationOptions) -> Void) {
        completionHandler([.banner, .sound])
    }

    func userNotificationCenter(_ center: UNUserNotificationCenter,
                                didReceive response: UNNotificationResponse,
                                withCompletionHandler completionHandler: @escaping () -> Void) {
        let path = response.notification.request.content.userInfo["url"] as? String
        DispatchQueue.main.async {
            self.open(path)
            completionHandler()
        }
    }

    // MARK: Deep links

    /// `scheme://pings/3` opens `/pings/3`.
    @objc private func handleURLEvent(_ event: NSAppleEventDescriptor,
                                      withReplyEvent reply: NSAppleEventDescriptor) {
        guard let link = event.paramDescriptor(forKeyword: keyDirectObject)?.stringValue,
              let parts = URLComponents(string: link)
        else { return }
        let host = parts.percentEncodedHost ?? ""
        let query = parts.percentEncodedQuery.map { "?\($0)" } ?? ""
        let path = host.isEmpty ? parts.percentEncodedPath : "/" + host + parts.percentEncodedPath
        open((path.isEmpty ? "/" : path) + query)
    }

    /// Bring the window forward, on `path` when it is one of the app's.
    private func open(_ path: String?) {
        NSApp.activate(ignoringOtherApps: true)
        window?.makeKeyAndOrderFront(nil)
        guard let path else { return }
        guard loaded, let home else {
            pendingPath = path
            return
        }
        guard let url = URL(string: path, relativeTo: home)?.absoluteURL,
              isHome(scheme: url.scheme, host: url.host, port: url.port)
        else { return }
        webView.load(URLRequest(url: url))
    }

    // MARK: Navigation

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        spinner.stopAnimation(nil)
        loaded = true
        if let path = pendingPath {
            pendingPath = nil
            open(path)
        }
    }

    func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
        showLoadError(error)
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!,
                 withError error: Error) {
        showLoadError(error)
    }

    func webViewWebContentProcessDidTerminate(_ webView: WKWebView) { webView.reload() }

    func webView(_ webView: WKWebView, decidePolicyFor action: WKNavigationAction,
                 decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        if action.shouldPerformDownload {
            decisionHandler(.download)
        } else if let url = action.request.url, ["mailto", "tel"].contains(url.scheme) {
            NSWorkspace.shared.open(url)
            decisionHandler(.cancel)
        } else {
            decisionHandler(.allow)
        }
    }

    func webView(_ webView: WKWebView, decidePolicyFor response: WKNavigationResponse,
                 decisionHandler: @escaping (WKNavigationResponsePolicy) -> Void) {
        let http = response.response as? HTTPURLResponse
        let disposition = http?.value(forHTTPHeaderField: "Content-Disposition") ?? ""
        let attachment = disposition.lowercased().hasPrefix("attachment")
        decisionHandler(attachment || !response.canShowMIMEType ? .download : .allow)
    }

    /// target="_blank" and window.open: the app's own pages stay in this window,
    /// the others go to the browser.
    func webView(_ webView: WKWebView, createWebViewWith configuration: WKWebViewConfiguration,
                 for action: WKNavigationAction, windowFeatures: WKWindowFeatures) -> WKWebView? {
        guard let url = action.request.url else { return nil }
        if isHome(scheme: url.scheme, host: url.host, port: url.port) {
            webView.load(action.request)
        } else if ["http", "https"].contains(url.scheme) {
            NSWorkspace.shared.open(url)
        }
        return nil
    }

    private func showLoadError(_ error: Error) {
        let failure = error as NSError
        // A redirect or a second click cancels a load; a download interrupts one
        // (WebKitErrorDomain 102). Neither is an error.
        if failure.code == NSURLErrorCancelled { return }
        if failure.domain == "WebKitErrorDomain" && failure.code == 102 { return }

        spinner.stopAnimation(nil)
        let alert = NSAlert()
        alert.messageText = "\(appName) could not load the page"
        alert.informativeText = error.localizedDescription
        alert.addButton(withTitle: "Retry")
        alert.addButton(withTitle: loaded ? "Cancel" : "Quit")
        if alert.runModal() == .alertFirstButtonReturn {
            let failed = failure.userInfo[NSURLErrorFailingURLErrorKey] as? URL
            if let url = failed ?? home { webView.load(URLRequest(url: url)) }
        } else if !loaded {
            NSApp.terminate(nil)
        }
    }

    private func showFatal(_ message: String) {
        spinner.stopAnimation(nil)
        let alert = NSAlert()
        alert.alertStyle = .critical
        alert.messageText = "\(appName) has to stop"
        alert.informativeText = message
        alert.addButton(withTitle: "Quit")
        alert.addButton(withTitle: "Copy details and quit")
        if alert.runModal() == .alertSecondButtonReturn { copy(message) }
        NSApp.terminate(nil)
    }

    // MARK: Downloads

    func webView(_ webView: WKWebView, navigationAction: WKNavigationAction,
                 didBecome download: WKDownload) {
        download.delegate = self
    }

    func webView(_ webView: WKWebView, navigationResponse: WKNavigationResponse,
                 didBecome download: WKDownload) {
        download.delegate = self
    }

    func download(_ download: WKDownload, decideDestinationUsing response: URLResponse,
                  suggestedFilename: String, completionHandler: @escaping (URL?) -> Void) {
        let panel = NSSavePanel()
        panel.nameFieldStringValue = suggestedFilename
        panel.beginSheetModal(for: window) { answer in
            guard answer == .OK, let url = panel.url else {
                completionHandler(nil)
                return
            }
            // The panel asked before replacing; WKDownload refuses to.
            try? FileManager.default.removeItem(at: url)
            completionHandler(url)
        }
    }

    func download(_ download: WKDownload, didFailWithError error: Error, resumeData: Data?) {
        if (error as NSError).code == NSURLErrorCancelled { return }
        NSAlert(error: error).runModal()
    }

    // MARK: What a web view leaves to its host

    /// `<input type="file">`: without this, the click does nothing.
    func webView(_ webView: WKWebView, runOpenPanelWith parameters: WKOpenPanelParameters,
                 initiatedByFrame frame: WKFrameInfo,
                 completionHandler: @escaping ([URL]?) -> Void) {
        let panel = NSOpenPanel()
        panel.allowsMultipleSelection = parameters.allowsMultipleSelection
        panel.canChooseDirectories = parameters.allowsDirectories
        panel.beginSheetModal(for: window) { answer in
            completionHandler(answer == .OK ? panel.urls : nil)
        }
    }

    func webView(_ webView: WKWebView, runJavaScriptAlertPanelWithMessage message: String,
                 initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping () -> Void) {
        let alert = NSAlert()
        alert.messageText = message
        alert.beginSheetModal(for: window) { _ in completionHandler() }
    }

    func webView(_ webView: WKWebView, runJavaScriptConfirmPanelWithMessage message: String,
                 initiatedByFrame frame: WKFrameInfo,
                 completionHandler: @escaping (Bool) -> Void) {
        let alert = NSAlert()
        alert.messageText = message
        alert.addButton(withTitle: "OK")
        alert.addButton(withTitle: "Cancel")
        alert.beginSheetModal(for: window) { completionHandler($0 == .alertFirstButtonReturn) }
    }

    func webView(_ webView: WKWebView, runJavaScriptTextInputPanelWithPrompt prompt: String,
                 defaultText: String?, initiatedByFrame frame: WKFrameInfo,
                 completionHandler: @escaping (String?) -> Void) {
        let field = NSTextField(frame: NSRect(x: 0, y: 0, width: 260, height: 24))
        field.stringValue = defaultText ?? ""
        let alert = NSAlert()
        alert.messageText = prompt
        alert.accessoryView = field
        alert.addButton(withTitle: "OK")
        alert.addButton(withTitle: "Cancel")
        alert.beginSheetModal(for: window) {
            completionHandler($0 == .alertFirstButtonReturn ? field.stringValue : nil)
        }
    }

    /// Camera and microphone, for the app's own pages. The person is asked.
    func webView(_ webView: WKWebView, requestMediaCapturePermissionFor origin: WKSecurityOrigin,
                 initiatedByFrame frame: WKFrameInfo, type: WKMediaCaptureType,
                 decisionHandler: @escaping (WKPermissionDecision) -> Void) {
        decisionHandler(isHome(origin) ? .prompt : .deny)
    }

    // MARK: Menus

    @objc private func reloadPage() {
        if webView.url != nil { webView.reload() }
    }
    @objc private func goBack() { webView.goBack() }
    @objc private func goForward() { webView.goForward() }

    /// ⌘C, ⌘V and ⌘Q only work in a web view when the menus carry them.
    private func buildMenu() {
        let main = NSMenu()
        func menu(_ title: String) -> NSMenu {
            let item = NSMenuItem()
            let menu = NSMenu(title: title)
            item.submenu = menu
            main.addItem(item)
            return menu
        }

        let app = menu(appName)
        app.addItem(withTitle: "About \(appName)",
                    action: #selector(NSApplication.orderFrontStandardAboutPanel(_:)),
                    keyEquivalent: "")
        app.addItem(.separator())
        app.addItem(withTitle: "Hide \(appName)", action: #selector(NSApplication.hide(_:)),
                    keyEquivalent: "h")
        let others = app.addItem(withTitle: "Hide Others",
                                 action: #selector(NSApplication.hideOtherApplications(_:)),
                                 keyEquivalent: "h")
        others.keyEquivalentModifierMask = [.command, .option]
        app.addItem(.separator())
        app.addItem(withTitle: "Quit \(appName)", action: #selector(NSApplication.terminate(_:)),
                    keyEquivalent: "q")

        let file = menu("File")
        file.addItem(withTitle: "Print…", action: #selector(printPage), keyEquivalent: "p")
        file.addItem(withTitle: "Close Window", action: #selector(NSWindow.performClose(_:)),
                     keyEquivalent: "w")

        // They go down the responder chain to the web view.
        let edit = menu("Edit")
        edit.addItem(withTitle: "Undo", action: Selector(("undo:")), keyEquivalent: "z")
        edit.addItem(withTitle: "Redo", action: Selector(("redo:")), keyEquivalent: "Z")
        edit.addItem(.separator())
        edit.addItem(withTitle: "Cut", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        edit.addItem(withTitle: "Copy", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        edit.addItem(withTitle: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        edit.addItem(withTitle: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")

        let view = menu("View")
        view.addItem(withTitle: "Reload", action: #selector(reloadPage), keyEquivalent: "r")
        view.addItem(withTitle: "Back", action: #selector(goBack), keyEquivalent: "[")
        view.addItem(withTitle: "Forward", action: #selector(goForward), keyEquivalent: "]")
        view.addItem(.separator())
        let fullScreen = view.addItem(withTitle: "Enter Full Screen",
                                      action: #selector(NSWindow.toggleFullScreen(_:)),
                                      keyEquivalent: "f")
        fullScreen.keyEquivalentModifierMask = [.command, .control]

        let windows = menu("Window")
        windows.addItem(withTitle: "Minimize", action: #selector(NSWindow.performMiniaturize(_:)),
                        keyEquivalent: "m")
        windows.addItem(withTitle: "Zoom", action: #selector(NSWindow.performZoom(_:)),
                        keyEquivalent: "")
        NSApp.windowsMenu = windows
        NSApp.mainMenu = main
    }
}

let application = NSApplication.shared
let delegate = AppDelegate()
application.setActivationPolicy(.regular)
application.delegate = delegate

// SIGTERM and SIGINT quit like the menu does, so the server is never left behind.
let signals = [SIGTERM, SIGINT].map { number -> DispatchSourceSignal in
    signal(number, SIG_IGN)
    let source = DispatchSource.makeSignalSource(signal: number, queue: .main)
    source.setEventHandler { application.terminate(nil) }
    source.resume()
    return source
}
application.run()
