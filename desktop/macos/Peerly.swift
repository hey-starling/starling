import AppKit
import Darwin
import UserNotifications
import WebKit

private let BRAND = "Starling"

enum PeerlyLang: String {
    case zh
    case en

    static var current: PeerlyLang = detectInitial()

    static func parse(_ raw: String?) -> PeerlyLang? {
        guard let lower = raw?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased(), !lower.isEmpty else {
            return nil
        }
        if lower.hasPrefix("en") { return .en }
        if lower.hasPrefix("zh") { return .zh }
        return nil
    }

    static func parseExact(_ raw: String?) -> PeerlyLang? {
        guard let lower = raw?.trimmingCharacters(in: .whitespacesAndNewlines).lowercased(), !lower.isEmpty else {
            return nil
        }
        switch lower {
        case "zh", "zh-cn", "zh-hans": return .zh
        case "en", "en-us": return .en
        default: return nil
        }
    }

    static func parseLocale(_ raw: String?) -> PeerlyLang? {
        guard let trimmed = raw?.trimmingCharacters(in: .whitespacesAndNewlines), !trimmed.isEmpty else {
            return nil
        }
        let separators = CharacterSet(charactersIn: ".@_-")
        let primary = trimmed.components(separatedBy: separators).first?.lowercased() ?? ""
        switch primary {
        case "", "c", "posix": return nil
        case "zh": return .zh
        default: return .en
        }
    }

    static func detectInitial(
        environment env: [String: String] = ProcessInfo.processInfo.environment,
        preferredLanguages: [String] = Locale.preferredLanguages
    ) -> PeerlyLang {
        let configURL: URL = {
            if let custom = env["REASON_NETWORK_HOME"], !custom.isEmpty {
                return URL(fileURLWithPath: custom).appendingPathComponent("config.toml")
            }
            let home = FileManager.default.homeDirectoryForCurrentUser
            let starling = home.appendingPathComponent(".starling/config.toml")
            if FileManager.default.fileExists(atPath: starling.path) { return starling }
            let peerly = home.appendingPathComponent(".peerly/config.toml")
            if FileManager.default.fileExists(atPath: peerly.path) { return peerly }
            return home.appendingPathComponent(".reason/network/config.toml")
        }()
        if let text = try? String(contentsOf: configURL, encoding: .utf8) {
            for line in text.split(separator: "\n") {
                let trimmed = line.trimmingCharacters(in: .whitespacesAndNewlines)
                if trimmed.hasPrefix("[") { break }
                if let eq = trimmed.firstIndex(of: "=") {
                    let key = trimmed[..<eq].trimmingCharacters(in: .whitespaces)
                    if key == "language" {
                        let rhs = trimmed[trimmed.index(after: eq)...]
                            .split(separator: "#", maxSplits: 1, omittingEmptySubsequences: false).first ?? ""
                        let unquoted = rhs.trimmingCharacters(in: CharacterSet(charactersIn: " \t\r\"'"))
                        if let parsed = parseExact(unquoted) { return parsed }
                    }
                }
            }
        }
        if let val = env["PEERLY_LANG"], let parsed = parseLocale(val) {
            return parsed
        }
        for tag in preferredLanguages {
            if let parsed = parseLocale(tag) {
                return parsed
            }
        }
        for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
            if let val = env[key], let parsed = parseLocale(val) {
                return parsed
            }
        }
        return .en
    }

    static func pick(_ zh: String, _ en: String) -> String {
        current == .en ? en : zh
    }
}

/// Captures the latest primary mouse-down event so the embedded web UI can initiate a native window drag.
private final class PeerlyWindow: NSWindow {
    var lastLeftMouseDown: NSEvent?

    override func sendEvent(_ event: NSEvent) {
        if event.type == .leftMouseDown {
            lastLeftMouseDown = event
        } else if event.type == .leftMouseUp {
            lastLeftMouseDown = nil
        }
        super.sendEvent(event)
    }
}

// The daemon owns authentication and project changes. This window hosts its local project page.
final class ProjectWindow: NSObject, WKNavigationDelegate, WKUIDelegate, NSWindowDelegate,
    WKScriptMessageHandlerWithReply {
    /// The bridge is available only to the local project page's main frame.
    static let bridge = "peerly"
    enum UpdateRequest: String {
        case updateStatus
        case checkForUpdates

        var trayKey: String {
            switch self {
            case .updateStatus: return "update_status"
            case .checkForUpdates: return "check_updates"
            }
        }
    }

    private let requestUpdate: (UpdateRequest) -> Bool
    private let requestReconnect: (String?) -> Bool
    private let onLanguageChange: (PeerlyLang) -> Void
    private var window: PeerlyWindow?
    private var web: WKWebView?
    private var origin: URL?
    private var pendingPane: String?
    private var closePending = false
    private var navigationRetryUsed = false

    init(requestUpdate: @escaping (UpdateRequest) -> Bool,
         requestReconnect: @escaping (String?) -> Bool = { _ in false },
         onLanguageChange: @escaping (PeerlyLang) -> Void = { _ in }) {
        self.requestUpdate = requestUpdate
        self.requestReconnect = requestReconnect
        self.onLanguageChange = onLanguageChange
    }

    var currentPort: Int? { origin?.port }

    static func projectURL(_ raw: String) -> URL? {
        guard var parts = URLComponents(string: raw.trimmingCharacters(in: .whitespacesAndNewlines)),
              parts.scheme == "http", parts.host == "127.0.0.1", let port = parts.port, (1...65535).contains(port),
              parts.user == nil, parts.password == nil, parts.query == nil, parts.path == "/",
              let fragment = parts.fragment, fragment.hasPrefix("token="),
              fragment.count == 70,
              fragment.dropFirst(6).allSatisfy({ "0123456789abcdef".contains($0) })
        else { return nil }
        parts.path = "/projects"
        return parts.url
    }

    static func allows(_ url: URL, from origin: URL) -> Bool {
        url.scheme == "http" && url.host == "127.0.0.1" && url.port == origin.port
            && url.user == nil && url.password == nil && url.path == "/projects" && url.query == nil
    }

    static func externalURL(_ raw: String) -> URL? {
        guard let url = URL(string: raw), let scheme = url.scheme?.lowercased(),
              scheme == "http" || scheme == "https", let host = url.host, !host.isEmpty
        else { return nil }
        return url
    }

    func show(_ url: URL, pendingPane: String? = nil) {
        origin = url
        self.pendingPane = pendingPane
        if let window = window, let web = web {
            if window.isMiniaturized { window.deminiaturize(nil) }
            web.load(URLRequest(url: url))
            window.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
            return
        }
        let preferredSize = NSSize(width: 1160, height: 760)
        let available = NSScreen.main?.visibleFrame.size ?? preferredSize
        let size = NSSize(width: min(preferredSize.width, available.width),
                          height: min(preferredSize.height, available.height))
        let style: NSWindow.StyleMask = [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView]
        let content = NSWindow.contentRect(forFrameRect: NSRect(origin: .zero, size: size), styleMask: style)
        let window = PeerlyWindow(contentRect: content, styleMask: style, backing: .buffered, defer: false)
        window.title = "Starling"
        window.titleVisibility = .hidden
        window.titlebarAppearsTransparent = true
        window.titlebarSeparatorStyle = .none
        window.isMovableByWindowBackground = true
        window.backgroundColor = NSColor(srgbRed: 245.0 / 255, green: 246.0 / 255, blue: 247.0 / 255, alpha: 1)
        window.appearance = NSAppearance(named: .aqua)
        window.minSize = NSSize(width: min(720, size.width), height: min(400, size.height))
        window.isReleasedWhenClosed = false
        window.delegate = self
        window.setFrameAutosaveName("StarlingProjectWindow")
        window.center()
        let configuration = WKWebViewConfiguration()
        configuration.websiteDataStore = .nonPersistent()
        configuration.userContentController.addScriptMessageHandler(self, contentWorld: .page, name: Self.bridge)
        let web = WKWebView(frame: .zero, configuration: configuration)
        web.navigationDelegate = self
        web.uiDelegate = self
        web.allowsBackForwardNavigationGestures = false
        window.contentView = web
        self.window = window
        self.web = web
        web.load(URLRequest(url: url))
        window.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
    }

    func reveal() -> Bool {
        guard let window = window else { return false }
        if window.isMiniaturized { window.deminiaturize(nil) }
        window.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
        return true
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool {
        guard window === sender, let web = web else { return true }
        guard !closePending, sender.attachedSheet == nil else { return false }
        closePending = true
        // Closing the AppKit window doesn't dispatch the page's beforeunload event.
        web.evaluateJavaScript("typeof hasUnsavedProjectChanges === 'function' && hasUnsavedProjectChanges()") {
            [weak self, weak sender, weak web] result, _ in
            guard let self, let sender, let web, self.window === sender, self.web === web else { return }
            guard sender.attachedSheet == nil else {
                self.closePending = false
                return
            }
            if result as? Bool != true {
                sender.close()
                return
            }
            let alert = NSAlert()
            alert.messageText = PeerlyLang.pick("放弃未保存的修改？", "Discard unsaved changes?")
            alert.informativeText = PeerlyLang.pick(
                "关闭项目窗口后，未保存的修改会丢失。",
                "Closing the window will discard your unsaved changes."
            )
            alert.addButton(withTitle: PeerlyLang.pick("继续编辑", "Keep Editing")).keyEquivalent = "\u{1b}"
            alert.addButton(withTitle: PeerlyLang.pick("放弃修改", "Discard")).hasDestructiveAction = true
            alert.beginSheetModal(for: sender) { [weak self, weak sender] response in
                guard let self, let sender, self.window === sender else { return }
                self.closePending = false
                if response == .alertSecondButtonReturn { sender.close() }
            }
        }
        return false
    }

    func windowDidResignKey(_ notification: Notification) {
        window?.lastLeftMouseDown = nil
    }

    func windowWillClose(_ notification: Notification) {
        closePending = false
        navigationRetryUsed = false
        pendingPane = nil
        window?.lastLeftMouseDown = nil
        web?.configuration.userContentController.removeScriptMessageHandler(forName: Self.bridge, contentWorld: .page)
        web?.stopLoading()
        web?.navigationDelegate = nil
        web?.uiDelegate = nil
        web = nil
        origin = nil
        window = nil
    }

    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        guard webView === web else { return }
        navigationRetryUsed = false
        guard let pane = pendingPane else { return }
        pendingPane = nil
        openPane(pane)
    }

    func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        guard webView === web else { return }
        let nsError = error as NSError
        if nsError.domain == NSURLErrorDomain && nsError.code == NSURLErrorCancelled { return }
        guard !navigationRetryUsed else { return }
        navigationRetryUsed = true
        _ = requestReconnect(pendingPane)
    }

    func openPane(_ pane: String) {
        web?.callAsyncJavaScript(
            "window.dispatchEvent(new CustomEvent('peerly-open-pane', { detail: pane }))",
            arguments: ["pane": pane], in: nil, in: .page, completionHandler: nil)
    }

    func webView(_ webView: WKWebView, decidePolicyFor navigationAction: WKNavigationAction,
                 decisionHandler: @escaping (WKNavigationActionPolicy) -> Void) {
        guard let url = navigationAction.request.url, let origin = origin,
              navigationAction.targetFrame?.isMainFrame == true, Self.allows(url, from: origin)
        else { decisionHandler(.cancel); return }
        decisionHandler(.allow)
    }

    /// Whether a message comes from the project page itself: its main frame, at the engine it was opened from.
    static func trusts(_ frame: WKFrameInfo, from origin: URL) -> Bool {
        let at = frame.securityOrigin
        return frame.isMainFrame && at.protocol == "http" && at.host == "127.0.0.1" && at.port == origin.port
    }

    /// Validates that a recorded left-mouse-down event can safely start a native window drag right now.
    static func dragEvent(for window: NSWindow, candidate: NSEvent?, pressedButtons: Int) -> NSEvent? {
        guard window.attachedSheet == nil,
              (pressedButtons & 1) != 0,
              let event = candidate,
              event.type == .leftMouseDown,
              event.windowNumber == window.windowNumber
        else { return nil }
        return event
    }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage,
                               replyHandler: @escaping (Any?, String?) -> Void) {
        guard let window = window, let origin = origin, Self.trusts(message.frameInfo, from: origin),
              let op = (message.body as? [String: Any])?["op"] as? String
        else { replyHandler(nil, "refused"); return }
        if op == "startDrag" {
            guard let event = Self.dragEvent(for: window, candidate: window.lastLeftMouseDown,
                                             pressedButtons: NSEvent.pressedMouseButtons)
            else {
                replyHandler(false, nil)
                return
            }
            window.lastLeftMouseDown = nil
            replyHandler(true, nil)
            window.performDrag(with: event)
            return
        }
        if let request = UpdateRequest(rawValue: op) {
            if requestUpdate(request) { replyHandler(true, nil) }
            else {
                replyHandler(
                    nil,
                    PeerlyLang.pick("更新服务暂不可用，请稍后重试。", "Update service is temporarily unavailable. Please try again later.")
                )
            }
            return
        }
        if op == "setLanguage" {
            if let lang = PeerlyLang.parse((message.body as? [String: Any])?["language"] as? String) {
                onLanguageChange(lang)
            }
            replyHandler(true, nil)
            return
        }
        if op == "openFeishuConsole" {
            replyHandler(NSWorkspace.shared.open(URL(string: "https://open.feishu.cn/app")!), nil)
            return
        }
        if op == "openExternalUrl" {
            guard let raw = (message.body as? [String: Any])?["url"] as? String,
                  let url = Self.externalURL(raw)
            else { replyHandler(nil, "refused"); return }
            replyHandler(NSWorkspace.shared.open(url), nil)
            return
        }
        if op == "reconnect" {
            let pane = (message.body as? [String: Any])?["pane"] as? String
            if requestReconnect(pane) { replyHandler(true, nil) }
            else {
                replyHandler(
                    nil,
                    PeerlyLang.pick("无法重新连接引擎，请关闭窗口后重新打开。", "Cannot reconnect to the engine. Close and reopen the window.")
                )
            }
            return
        }
        guard op == "pickFolders" else { replyHandler(nil, "refused"); return }
        guard window.attachedSheet == nil else { replyHandler([String](), nil); return }
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = true
        panel.canCreateDirectories = false
        panel.prompt = PeerlyLang.pick("关联", "Link")
        panel.message = PeerlyLang.pick("选择要关联到项目的文件夹", "Choose folders to link to this project")
        panel.beginSheetModal(for: window) { response in
            replyHandler(response == .OK ? panel.urls.map { $0.path } : [String](), nil)
        }
    }

    func showUpdateStatus(_ status: [String: Any]) {
        web?.callAsyncJavaScript(
            "window.dispatchEvent(new CustomEvent('peerly-update-status', { detail: status }))",
            arguments: ["status": status], in: nil, in: .page, completionHandler: nil)
    }

    func webView(_ webView: WKWebView, runJavaScriptConfirmPanelWithMessage message: String,
                 initiatedByFrame frame: WKFrameInfo, completionHandler: @escaping (Bool) -> Void) {
        guard let window = window, window.attachedSheet == nil else { completionHandler(false); return }
        let alert = NSAlert()
        alert.messageText = message
        alert.addButton(withTitle: PeerlyLang.pick("确定", "OK"))
        alert.addButton(withTitle: PeerlyLang.pick("取消", "Cancel"))
        alert.beginSheetModal(for: window) { completionHandler($0 == .alertFirstButtonReturn) }
    }
}

// The engine inside the app is the only one on this Mac: `reason-network peerly` links the command line to it and has
// the login service run it. Peerly itself shows the menu bar icon and the island (`reason-network tray`) while it is
// open. Quitting takes only those away; the daemon goes on. An update replaces this whole app; Peerly sees its bundle
// change and reopens from the new one.
// The signed bundle is read-only. Runtime bookkeeping belongs to this user.
// What the engine has to tell its person while the island can't show it, Peerly posts as its own banner: the tray says
// what to post on its stdout, a JSON line each (`{"post": …}`), and hears on its stdin what came of it, whether the
// system lets Peerly show banners, and which one was clicked.
final class PeerlyApp: NSObject, NSApplicationDelegate, UNUserNotificationCenterDelegate {
    private var tray: Process?
    private var trayInput: FileHandle?
    private let trayWriteQueue = DispatchQueue(label: "com.starling.app.tray-write")
    private var trayOutput = Data()
    // Clicks on banners that came before the tray started (Peerly opened by one): handed to it once it has.
    private var pendingClicks: [Any] = []
    private var messageLinks = MessageLinks()
    private lazy var projectWindow = ProjectWindow(
        requestUpdate: { [weak self] request in self?.requestUpdate(request) ?? false },
        requestReconnect: { [weak self] pane in self?.reconnectProjects(pane: pane) ?? false },
        onLanguageChange: { [weak self] lang in self?.applyLanguage(lang) }
    )
    private var openingProjects = false
    private var reconnectingProjects = false
    private var trayReady = false
    private var allowed: Bool?
    private var settingsWatch: Timer?
    private var trayStarted = Date.distantPast
    private var trayFailures = 0
    private var terminating = false
    private var quitSignal: DispatchSourceSignal?
    private var bundleWatch: Timer?
    private var openedVersion: String?
    private var lockFD: Int32 = -1
    private var log: FileHandle?
    private let home = FileManager.default.homeDirectoryForCurrentUser
    private lazy var folder = home.appendingPathComponent("Library/Application Support/Peerly", isDirectory: true)
    private lazy var engine = Bundle.main.url(forResource: "starling", withExtension: nil)

    // Fixed lifecycle/link stages and canonical message IDs only: no environment,
    // credentials, message contents, URLs, or child-process output.
    private func record(_ message: String) {
        guard let data = "\(Date().timeIntervalSince1970) \(message)\n".data(using: .utf8) else { return }
        try? log?.write(contentsOf: data)
    }

    private func writePID(_ pid: Int32, name: String) throws {
        let url = folder.appendingPathComponent(name)
        try String(pid).write(to: url, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: url.path)
    }

    // The version of the app now at this bundle's path, read from disk: an update moves a new app into it.
    private func bundleVersion() -> String? {
        let info = Bundle.main.bundleURL.appendingPathComponent("Contents/Info.plist")
        guard let data = try? Data(contentsOf: info),
              let plist = try? PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any]
        else { return nil }
        return plist["CFBundleVersion"] as? String
    }

    func applyLanguage(_ lang: PeerlyLang) {
        guard PeerlyLang.current != lang else { return }
        PeerlyLang.current = lang
        NSApp.mainMenu = PeerlyApp.buildMainMenu(delegate: self)
    }

    static func buildMainMenu(delegate: PeerlyApp) -> NSMenu {
        let menu = NSMenu()
        let appMenu = NSMenu()
        let projects = NSMenuItem(
            title: PeerlyLang.pick("项目设置…", "Project Settings…"),
            action: #selector(PeerlyApp.openProjects),
            keyEquivalent: ","
        )
        projects.target = delegate
        appMenu.addItem(projects)
        appMenu.addItem(.separator())
        appMenu.addItem(NSMenuItem(
            title: PeerlyLang.pick("退出 \(BRAND)（后台服务继续运行）", "Quit \(BRAND) (Background Service Keeps Running)"),
            action: #selector(NSApplication.terminate(_:)),
            keyEquivalent: "q"
        ))
        let item = NSMenuItem()
        item.submenu = appMenu
        menu.addItem(item)
        let edit = NSMenu(title: PeerlyLang.pick("编辑", "Edit"))
        for (title, action, key) in [
            (PeerlyLang.pick("撤销", "Undo"), "undo:", "z"),
            (PeerlyLang.pick("重做", "Redo"), "redo:", "Z"),
            (PeerlyLang.pick("剪切", "Cut"), "cut:", "x"),
            (PeerlyLang.pick("复制", "Copy"), "copy:", "c"),
            (PeerlyLang.pick("粘贴", "Paste"), "paste:", "v"),
            (PeerlyLang.pick("全选", "Select All"), "selectAll:", "a"),
        ] {
            edit.addItem(NSMenuItem(title: title, action: Selector(action), keyEquivalent: key))
        }
        let editItem = NSMenuItem()
        editItem.submenu = edit
        menu.addItem(editItem)
        return menu
    }

    private func fail(_ text: String) {
        record("launcher failed")
        let alert = NSAlert()
        alert.messageText = PeerlyLang.pick("\(BRAND) 未能启动", "\(BRAND) Failed to Start")
        alert.informativeText = text
        alert.runModal()
        NSApp.terminate(nil)
    }

    // Set before launching ends, so a click on a banner that opened Peerly reaches it.
    func applicationWillFinishLaunching(_ notification: Notification) {
        UNUserNotificationCenter.current().delegate = self
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        signal(SIGTERM, SIG_IGN)
        // A tray gone mid-write must not take Peerly with it: the write fails instead.
        signal(SIGPIPE, SIG_IGN)
        let source = DispatchSource.makeSignalSource(signal: SIGTERM, queue: .main)
        source.setEventHandler { NSApp.terminate(nil) }
        source.resume()
        quitSignal = source
        do {
            let files = FileManager.default
            try files.createDirectory(at: folder, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
            try files.setAttributes([.posixPermissions: 0o700], ofItemAtPath: folder.path)
            lockFD = open(folder.appendingPathComponent("launcher.lock").path, O_CREAT | O_RDWR | O_CLOEXEC, 0o600)
            guard lockFD >= 0, flock(lockFD, LOCK_EX | LOCK_NB) == 0 else {
                throw NSError(domain: BRAND, code: 1, userInfo: [NSLocalizedDescriptionKey: PeerlyLang.pick(
                    "\(BRAND) 已在运行，或无法锁定运行目录。",
                    "\(BRAND) is already running, or its runtime directory could not be locked."
                )])
            }
            let logURL = folder.appendingPathComponent("launcher.log")
            if !files.fileExists(atPath: logURL.path) {
                guard files.createFile(atPath: logURL.path, contents: nil, attributes: [.posixPermissions: 0o600]) else {
                    throw CocoaError(.fileWriteUnknown)
                }
            }
            try files.setAttributes([.posixPermissions: 0o600], ofItemAtPath: logURL.path)
            log = try FileHandle(forWritingTo: logURL)
            try log?.seekToEnd()
            try writePID(getpid(), name: "launcher.pid")
            record("launcher started")
            guard engine != nil else {
                throw NSError(domain: BRAND, code: 2, userInfo: [NSLocalizedDescriptionKey: PeerlyLang.pick(
                    "应用组件缺失，请重新安装 \(BRAND)。",
                    "Application components are missing. Please reinstall \(BRAND)."
                )])
            }
            let path = Bundle.main.bundleURL.path
            guard !path.hasPrefix("/Volumes/"), !path.contains("/AppTranslocation/") else {
                throw NSError(domain: BRAND, code: 3, userInfo: [NSLocalizedDescriptionKey: PeerlyLang.pick(
                    "请先把 \(BRAND) 拖到“应用程序”文件夹，再从那里打开。",
                    "Move \(BRAND) to your Applications folder first, then open it from there."
                )])
            }
        } catch {
            fail(error.localizedDescription)
            return
        }
        openedVersion = bundleVersion()
        // Linking the command line and restarting the daemon on this engine can take a few seconds: off the main thread.
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let result = self?.adopt()
            DispatchQueue.main.async {
                guard let self = self, !self.terminating else { return }
                if let text = result ?? nil {
                    self.fail(text)
                    return
                }
                self.record("engine adopted")
                let showProjects = self.messageLinks.pending.isEmpty && self.pendingClicks.isEmpty
                self.startTray()
                self.watchBundle()
                self.askForBanners()
                if showProjects { self.openProjects() }
            }
        }
    }

    private static func fetchProjectURL(using engine: URL) -> URL? {
        let process = Process()
        let output = Pipe()
        process.executableURL = engine
        process.arguments = ["gui", "--url"]
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        do {
            try process.run()
            let data = output.fileHandleForReading.readDataToEndOfFile()
            process.waitUntilExit()
            if process.terminationStatus == 0 {
                return ProjectWindow.projectURL(String(decoding: data, as: UTF8.self))
            }
        } catch {}
        return nil
    }

    @objc func openProjects() {
        openWindow(pane: nil)
    }

    func openWindow(pane: String?) {
        if projectWindow.reveal() {
            if let pane = pane { projectWindow.openPane(pane) }
            return
        }
        if openingProjects { return }
        guard let engine = engine else { return }
        openingProjects = true
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let url = Self.fetchProjectURL(using: engine)
            DispatchQueue.main.async {
                guard let self = self, !self.terminating else { return }
                self.openingProjects = false
                if let url = url { self.projectWindow.show(url, pendingPane: pane) }
                else {
                    let alert = NSAlert()
                    alert.messageText = PeerlyLang.pick("无法打开 \(BRAND) 窗口", "Could Not Open \(BRAND) Window")
                    alert.informativeText = PeerlyLang.pick("请稍后从 \(BRAND) 菜单重新打开。", "Please try reopening from the \(BRAND) menu shortly.")
                    alert.runModal()
                }
            }
        }
    }

    /// Reconnects the open desktop window after a team switch restarts the daemon on a new loopback port.
    private func reconnectProjects(pane: String?) -> Bool {
        guard let engine = engine, !terminating else { return false }
        if reconnectingProjects { return true }
        reconnectingProjects = true
        let oldPort = projectWindow.currentPort
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            Thread.sleep(forTimeInterval: 0.35)
            var nextURL: URL?
            for attempt in 0..<40 {
                if let url = Self.fetchProjectURL(using: engine) {
                    if oldPort == nil || url.port != oldPort || attempt >= 8 {
                        nextURL = url
                        break
                    }
                }
                Thread.sleep(forTimeInterval: 0.25)
            }
            DispatchQueue.main.async {
                guard let self = self, !self.terminating else { return }
                self.reconnectingProjects = false
                if let url = nextURL {
                    self.projectWindow.show(url, pendingPane: pane)
                }
            }
        }
        return true
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        openProjects()
        return true
    }

    // Runs `reason-network peerly`. Nil when it succeeded, else what to tell the person (the engine's own words).
    private func adopt() -> String? {
        guard let engine = engine else {
            return PeerlyLang.pick("应用组件缺失，请重新安装 \(BRAND)。", "Application components are missing. Please reinstall \(BRAND).")
        }
        let process = Process()
        let errors = Pipe()
        process.executableURL = engine
        process.arguments = ["peerly"]
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = FileHandle.nullDevice
        process.standardError = errors
        do {
            try process.run()
        } catch {
            return PeerlyLang.pick("无法启动 \(BRAND) 的引擎。", "Could not start the \(BRAND) engine.")
        }
        let said = errors.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()
        if process.terminationStatus == 0 { return nil }
        let text = String(decoding: said, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
        let line = text.split(separator: "\n").last.map(String.init) ?? ""
        let plain = line.hasPrefix("Error: ") ? String(line.dropFirst(7)) : line
        return plain.isEmpty
            ? PeerlyLang.pick(
                "\(BRAND) 的引擎未能接管这台 Mac（退出码 \(process.terminationStatus)）。",
                "The \(BRAND) engine failed to take over this Mac (exit code \(process.terminationStatus))."
            )
            : String(plain.prefix(300))
    }

    static func installReadabilityHandler(on handle: FileHandle, onData: @escaping (Data) -> Void) {
        handle.readabilityHandler = { file in
            let data = file.availableData
            if data.isEmpty {
                file.readabilityHandler = nil
                return
            }
            onData(data)
        }
    }

    // The menu bar icon and the island. Closed by the person (exit 0): Peerly quits with it. Otherwise started again,
    // until it fails five times in a row within a minute of starting.
    private func startTray() {
        guard let engine = engine, !terminating else { return }
        let process = Process()
        process.executableURL = engine
        process.arguments = ["tray"]
        var environment = ProcessInfo.processInfo.environment
        environment["PEERLY_BANNERS"] = "1"
        process.environment = environment
        let input = Pipe()
        let output = Pipe()
        process.standardInput = input
        process.standardOutput = output
        process.standardError = FileHandle.nullDevice
        Self.installReadabilityHandler(on: output.fileHandleForReading) { [weak self, weak process] data in
            DispatchQueue.main.async { [weak self, weak process] in
                if let process = process { self?.heard(data, from: process) }
            }
        }
        process.terminationHandler = { [weak self] process in
            output.fileHandleForReading.readabilityHandler = nil
            DispatchQueue.main.async {
                guard let self = self else { return }
                if self.tray === process {
                    self.trayReady = false
                    self.trayInput = nil
                    self.trayOutput = Data()
                    self.projectWindow.showUpdateStatus([
                        "version": (Bundle.main.infoDictionary?["StarlingReleaseVersion"] as? String)
                            ?? (Bundle.main.infoDictionary?["PeerlyReleaseVersion"] as? String)
                            ?? "",
                        "state": "failed",
                        "detail": PeerlyLang.pick("更新服务暂不可用，请稍后重试。", "Update service is temporarily unavailable. Please try again later.")
                    ])
                }
                guard !self.terminating else { return }
                if process.terminationStatus == 0 {
                    self.record("island closed")
                    NSApp.terminate(nil)
                    return
                }
                self.record("island exited (\(process.terminationStatus))")
                self.trayFailures = Date().timeIntervalSince(self.trayStarted) < 60 ? self.trayFailures + 1 : 1
                guard self.trayFailures < 5 else {
                    NSApp.terminate(nil)
                    return
                }
                DispatchQueue.main.asyncAfter(deadline: .now() + 5) { self.startTray() }
            }
        }
        do {
            try process.run()
            tray = process
            trayInput = input.fileHandleForWriting
            trayStarted = Date()
            record("island started")
            if let allowed = allowed { tell(["allowed": allowed]) }

        } catch {
            fail(PeerlyLang.pick("无法显示 \(BRAND) 的菜单栏图标。", "Could not show \(BRAND)'s menu bar icon."))
        }
    }

    // What the tray said: whole lines only, the rest kept for the next read.
    private func heard(_ data: Data, from process: Process) {
        guard tray === process, trayInput != nil else { return }
        trayOutput.append(data)
        while let end = trayOutput.firstIndex(of: 0x0A) {
            let line = trayOutput.subdata(in: trayOutput.startIndex..<end)
            trayOutput.removeSubrange(trayOutput.startIndex...end)
            guard let said = try? JSONSerialization.jsonObject(with: line) as? [String: Any] else { continue }
            if said["ready"] as? Bool == true {
                trayReady = true
                flushMessages()
                let clicks = pendingClicks
                pendingClicks = []
                for click in clicks { tell(["clicked": click]) }
                continue
            }
            if let rawLang = said["language"] as? String, let lang = PeerlyLang.parse(rawLang) {
                applyLanguage(lang)
                continue
            }
            if let status = said["update_status"] as? [String: Any] {
                projectWindow.showUpdateStatus(status)
                continue
            }
            if let target = said["open_window"] as? String {
                openWindow(pane: target == "default" ? nil : target)
                continue
            }
            guard let banner = said["post"] as? [String: Any],
                  let id = banner["id"] as? String
            else { continue }
            post(id: id, title: banner["title"] as? String ?? "", body: banner["body"] as? String ?? "", click: banner["click"])
        }
    }

    // Tells the tray, a JSON line; nothing when it isn't running.
    // Writes happen on a dedicated serial queue so a full pipe never blocks the main thread.
    @discardableResult
    private func tell(_ said: [String: Any], onFailure: (() -> Void)? = nil) -> Bool {
        guard let input = trayInput, var line = try? JSONSerialization.data(withJSONObject: said) else { return false }
        line.append(0x0A)
        trayWriteQueue.async {
            do {
                try input.write(contentsOf: line)
            } catch {
                if let onFailure = onFailure {
                    DispatchQueue.main.async(execute: onFailure)
                }
            }
        }
        return true
    }

    private func requestUpdate(_ request: ProjectWindow.UpdateRequest) -> Bool {
        tell([request.trayKey: true])
    }

    func application(_ application: NSApplication, open urls: [URL]) {
        for url in urls {
            guard let id = peerlyMessageID(url.absoluteString), messageLinks.accept(url.absoluteString) else {
                record("message link invalid")
                messageFailure(PeerlyLang.pick(
                    "消息链接无效。请从源电脑的 \(BRAND) 消息窗口查看。",
                    "Invalid message link. Open it from the \(BRAND) message window on the source Mac."
                ))
                continue
            }
            record("message link received id=\(id)")
        }
        flushMessages()
    }

    private func flushMessages() {
        guard trayReady else { return }
        var failed = false
        messageLinks.flush { id in
            let sent = self.tell(["open_message": "starling://messages/" + id]) { [weak self] in
                guard let self = self, !self.terminating else { return }
                self.record("message link pipe failed id=\(id)")
                self.messageFailure(PeerlyLang.pick(
                    "未能把消息交给 \(BRAND) 菜单栏，请稍后再次点击。",
                    "Could not deliver the message to \(BRAND)'s menu bar. Click again shortly."
                ))
            }
            self.record("message link \(sent ? "routed" : "pipe failed") id=\(id)")
            failed = !sent
            return sent
        }
        if failed {
            messageFailure(PeerlyLang.pick(
                "未能把消息交给 \(BRAND) 菜单栏，请稍后再次点击。",
                "Could not deliver the message to \(BRAND)'s menu bar. Click again shortly."
            ))
        }
    }

    private func messageFailure(_ text: String) {
        let alert = NSAlert()
        alert.messageText = PeerlyLang.pick("无法打开这条 \(BRAND) 消息", "Could Not Open This \(BRAND) Message")
        alert.informativeText = text
        alert.runModal()
    }

    // Asks the system once to let Peerly show banners (it remembers the answer), then keeps saying whether it does:
    // its person may change that in System Settings at any time.
    private func askForBanners() {
        UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound]) { [weak self] _, _ in
            DispatchQueue.main.async { self?.checkBanners() }
        }
        settingsWatch = Timer.scheduledTimer(withTimeInterval: 30, repeats: true) { [weak self] _ in self?.checkBanners() }
    }

    private func checkBanners(then done: ((Bool) -> Void)? = nil) {
        UNUserNotificationCenter.current().getNotificationSettings { [weak self] settings in
            // Banners or alerts, not only Notification Center: what its person would see as it comes.
            let now = settings.authorizationStatus == .authorized && settings.alertStyle != .none
            DispatchQueue.main.async {
                guard let self = self else { return }
                if self.allowed != now {
                    self.allowed = now
                    self.tell(["allowed": now])
                }
                done?(now)
            }
        }
    }

    // Posts a banner, and tells the tray whether it was shown: only one the system took, and lets Peerly show.
    private func post(id: String, title: String, body: String, click: Any?) {
        checkBanners { [weak self] allowed in
            guard allowed else {
                self?.tell(["posted": ["id": id, "shown": false]])
                return
            }
            let content = UNMutableNotificationContent()
            content.title = title
            content.body = body
            content.sound = .default
            if let click = click, let data = try? JSONSerialization.data(withJSONObject: click) {
                content.userInfo = ["click": String(decoding: data, as: UTF8.self)]
            }
            let request = UNNotificationRequest(identifier: id, content: content, trigger: nil)
            UNUserNotificationCenter.current().add(request) { error in
                DispatchQueue.main.async { self?.tell(["posted": ["id": id, "shown": error == nil]]) }
            }
        }
    }

    // Shown while Peerly is in front too.
    func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent notification: UNNotification,
                                withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void) {
        completionHandler([.banner, .list, .sound])
    }

    // A banner clicked: where it goes is the tray's to take its person (its card, or the island list).
    func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse,
                                withCompletionHandler completionHandler: @escaping () -> Void) {
        defer { completionHandler() }
        guard response.actionIdentifier == UNNotificationDefaultActionIdentifier,
              let text = response.notification.request.content.userInfo["click"] as? String,
              let click = try? JSONSerialization.jsonObject(with: Data(text.utf8))
        else { return }
        DispatchQueue.main.async {
            if !self.trayReady {
                self.pendingClicks.append(click)
            } else {
                self.tell(["clicked": click])
            }
        }
    }

    #if PEERLY_MESSAGE_LINK_TEST
    static func checkMessageRouting() throws {
        let launch = "http://127.0.0.1:41234/#token=" + String(repeating: "a", count: 64)
        let projects = ProjectWindow.projectURL(launch + "\n")!
        precondition(projects.absoluteString == launch.replacingOccurrences(of: "/#", with: "/projects#"))
        precondition(ProjectWindow.allows(projects, from: projects))
        precondition(ProjectWindow.allows(URL(string: "http://127.0.0.1:41234/projects")!, from: projects))
        for raw in [launch.replacingOccurrences(of: "http:", with: "https:"),
                    launch.replacingOccurrences(of: "127.0.0.1", with: "localhost"),
                    launch.replacingOccurrences(of: "127.0.0.1", with: "user@127.0.0.1"),
                    launch.replacingOccurrences(of: "/#", with: "/?redirect=evil#"),
                    launch.replacingOccurrences(of: "token=", with: "token=wrong"),
                    launch + "&message=another"] {
            precondition(ProjectWindow.projectURL(raw) == nil, raw)
        }
        for raw in ["http://127.0.0.1:41235/projects", "https://example.com/projects",
                    "http://127.0.0.1:41234/", "http://127.0.0.1:41234/projects?redirect=elsewhere",
                    "file:///projects", "javascript:alert(1)"] {
            precondition(!ProjectWindow.allows(URL(string: raw)!, from: projects), raw)
        }
        print("PASS project window keeps the one-time token and rejects non-project or external navigation")
        for raw in ["http://example.com", "HTTPS://example.com/pull/99?q=1#123"] {
            precondition(ProjectWindow.externalURL(raw)?.absoluteString == raw, raw)
        }
        for raw in ["", "/relative", "//example.com", "http://", "https:///path", "https:example.com",
                    "javascript:alert(1)", "data:text/plain,test", "file:///tmp/file",
                    "starling://messages/id", "codex://threads/id"] {
            precondition(ProjectWindow.externalURL(raw) == nil, raw)
        }
        print("PASS board external URLs require HTTP or HTTPS and a host")
        let dragWindow = PeerlyWindow(
            contentRect: NSRect(x: 0, y: 0, width: 400, height: 300),
            styleMask: [.titled, .closable, .fullSizeContentView],
            backing: .buffered,
            defer: false
        )
        let down = NSEvent.mouseEvent(
            with: .leftMouseDown,
            location: NSPoint(x: 120, y: 120),
            modifierFlags: [],
            timestamp: ProcessInfo.processInfo.systemUptime,
            windowNumber: dragWindow.windowNumber,
            context: nil,
            eventNumber: 1,
            clickCount: 1,
            pressure: 1
        )!
        let up = NSEvent.mouseEvent(
            with: .leftMouseUp,
            location: NSPoint(x: 120, y: 120),
            modifierFlags: [],
            timestamp: ProcessInfo.processInfo.systemUptime,
            windowNumber: dragWindow.windowNumber,
            context: nil,
            eventNumber: 2,
            clickCount: 1,
            pressure: 0
        )!
        let otherWindowDown = NSEvent.mouseEvent(
            with: .leftMouseDown,
            location: NSPoint(x: 120, y: 120),
            modifierFlags: [],
            timestamp: ProcessInfo.processInfo.systemUptime,
            windowNumber: dragWindow.windowNumber + 99,
            context: nil,
            eventNumber: 3,
            clickCount: 1,
            pressure: 1
        )!
        dragWindow.sendEvent(down)
        precondition(dragWindow.lastLeftMouseDown === down)
        precondition(ProjectWindow.dragEvent(for: dragWindow, candidate: dragWindow.lastLeftMouseDown, pressedButtons: 1) === down)
        precondition(ProjectWindow.dragEvent(for: dragWindow, candidate: dragWindow.lastLeftMouseDown, pressedButtons: 0) == nil)
        precondition(ProjectWindow.dragEvent(for: dragWindow, candidate: up, pressedButtons: 1) == nil)
        precondition(ProjectWindow.dragEvent(for: dragWindow, candidate: otherWindowDown, pressedButtons: 1) == nil)
        dragWindow.sendEvent(up)
        precondition(dragWindow.lastLeftMouseDown == nil)
        precondition(ProjectWindow.dragEvent(for: dragWindow, candidate: dragWindow.lastLeftMouseDown, pressedButtons: 1) == nil)
        print("PASS project window tracks leftMouseDown and validates native drag events")
        let app = PeerlyApp()
        precondition(!app.requestUpdate(.checkForUpdates))
        let updates = Pipe()
        app.trayInput = updates.fileHandleForWriting
        precondition(app.requestUpdate(.updateStatus))
        precondition(app.requestUpdate(.checkForUpdates))
        app.trayWriteQueue.sync {}
        try updates.fileHandleForWriting.close()
        let requests = try String(decoding: updates.fileHandleForReading.readDataToEndOfFile(), as: UTF8.self)
            .split(separator: "\n")
            .map { try JSONSerialization.jsonObject(with: Data($0.utf8)) as? [String: Bool] }
        precondition(requests == [["update_status": true], ["check_updates": true]])
        app.trayInput = nil
        print("PASS project window requests use the tray update pipe and fail when it is unavailable")

        // A full pipe must not block the caller thread in tell(); once the reader drains, the queued line arrives.
        let fullPipe = Pipe()
        let writeFD = fullPipe.fileHandleForWriting.fileDescriptor
        let origFlags = fcntl(writeFD, F_GETFL)
        precondition(origFlags >= 0 && fcntl(writeFD, F_SETFL, origFlags | O_NONBLOCK) == 0)
        let filler = [UInt8](repeating: 0x20, count: 4096)
        var filledBytes = 0
        while true {
            let written = Darwin.write(writeFD, filler, filler.count)
            if written > 0 { filledBytes += written }
            else { break }
        }
        precondition(filledBytes > 0)
        precondition(fcntl(writeFD, F_SETFL, origFlags) == 0)
        app.trayInput = fullPipe.fileHandleForWriting
        let beforeTell = Date()
        precondition(app.requestUpdate(.updateStatus))
        precondition(Date().timeIntervalSince(beforeTell) < 0.5, "tell() must not block on a full pipe")
        let readGroup = DispatchGroup()
        readGroup.enter()
        var drained = Data()
        DispatchQueue.global().async {
            drained = fullPipe.fileHandleForReading.readDataToEndOfFile()
            readGroup.leave()
        }
        app.trayWriteQueue.sync {}
        try fullPipe.fileHandleForWriting.close()
        precondition(readGroup.wait(timeout: .now() + 5) == .success)
        let tail = String(decoding: drained.dropFirst(filledBytes), as: UTF8.self)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        let tailObj = try JSONSerialization.jsonObject(with: Data(tail.utf8)) as? [String: Bool]
        precondition(tailObj == ["update_status": true])
        app.trayInput = nil
        print("PASS tell() writes asynchronously on a serial queue without blocking on a full pipe")

        // EOF on the tray stdout pipe clears readabilityHandler so GCD does not spin at 100% CPU.
        let eofPipe = Pipe()
        PeerlyApp.installReadabilityHandler(on: eofPipe.fileHandleForReading) { _ in }
        try eofPipe.fileHandleForWriting.close()
        let eofDeadline = Date().addingTimeInterval(2.0)
        while eofPipe.fileHandleForReading.readabilityHandler != nil && Date() < eofDeadline {
            Thread.sleep(forTimeInterval: 0.01)
        }
        precondition(eofPipe.fileHandleForReading.readabilityHandler == nil, "EOF must clear readabilityHandler")
        print("PASS tray readabilityHandler clears itself on EOF")
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent("peerly-link-log-" + UUID().uuidString)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let logURL = folder.appendingPathComponent("launcher.log")
        FileManager.default.createFile(atPath: logURL.path, contents: nil)
        app.log = try FileHandle(forWritingTo: logURL)
        defer { try? app.log?.close(); try? FileManager.default.removeItem(at: folder) }
        let raw = "starling://messages/01ARZ3NDEKTSV4RRFFQ69G5FAV"
        let url = URL(string: raw)!
        // Invoke the actual delegate handler without launching the lifecycle, daemon or a host application.
        app.application(NSApplication.shared, open: [url, url])
        precondition(app.messageLinks.pending.count == 1 && !app.trayReady)
        let pipe = Pipe()
        let activeTray = Process()
        app.tray = activeTray
        app.trayInput = pipe.fileHandleForWriting
        let ready = Data("{\"ready\":true}\n".utf8)
        app.heard(ready, from: Process())
        precondition(!app.trayReady, "a replaced tray cannot change the active tray's state")
        app.heard(ready, from: activeTray)
        let first = pipe.fileHandleForReading.availableData
        let lines = String(data: first, encoding: .utf8)!.split(separator: "\n")
        precondition(lines.count == 1)
        let expected = ["open_message": raw]
        let coldValue = try JSONSerialization.jsonObject(with: Data(lines[0].utf8)) as! [String: String]
        precondition(coldValue == expected)
        precondition(app.messageLinks.pending.isEmpty)
        app.heard(ready, from: activeTray)
        precondition(app.messageLinks.pending.isEmpty)
        app.application(NSApplication.shared, open: [url])
        let warm = pipe.fileHandleForReading.availableData
        let warmValue = try JSONSerialization.jsonObject(with: warm) as! [String: String]
        precondition(warmValue == expected)
        let logged = try String(contentsOf: logURL, encoding: .utf8)
        precondition(logged.components(separatedBy: "message link received id=").count == 4)
        precondition(logged.components(separatedBy: "message link routed id=").count == 3)
        precondition(!logged.contains(raw))
        print("PASS actual Swift URL delegate -> cold queue -> ready handshake -> one stdin route; warm route")
        PeerlyLang.current = .zh
        precondition(PeerlyLang.pick("中", "EN") == "中")
        app.heard(Data("{\"language\":\"en\"}\n".utf8), from: activeTray)
        precondition(PeerlyLang.current == .en && PeerlyLang.pick("中", "EN") == "EN")
        app.heard(Data("{\"language\":\"zh\"}\n".utf8), from: activeTray)
        precondition(PeerlyLang.current == .zh)
        print("PASS Swift launcher parses language updates from tray pipe")

        // PeerlyLang.detectInitial() aligns with src/i18n.rs: exact config key, PEERLY_LANG, non-Chinese & fallback -> .en.
        let langDir = FileManager.default.temporaryDirectory.appendingPathComponent("peerly-lang-" + UUID().uuidString)
        try FileManager.default.createDirectory(at: langDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: langDir) }
        let cfg = langDir.appendingPathComponent("config.toml")
        try "language_fallback = \"zh\"\n".write(to: cfg, atomically: true, encoding: .utf8)
        precondition(
            PeerlyLang.detectInitial(
                environment: ["REASON_NETWORK_HOME": langDir.path],
                preferredLanguages: ["ja-JP"]
            ) == .en,
            "prefix-only key must not match language, and non-Chinese locale must resolve to .en"
        )
        precondition(
            PeerlyLang.detectInitial(
                environment: ["REASON_NETWORK_HOME": langDir.path, "PEERLY_LANG": "zh-Hans-CN"],
                preferredLanguages: ["en-US"]
            ) == .zh,
            "PEERLY_LANG must override OS preferredLanguages when config language is unset"
        )
        precondition(
            PeerlyLang.detectInitial(
                environment: ["REASON_NETWORK_HOME": langDir.path],
                preferredLanguages: []
            ) == .en,
            "empty fallback must resolve to .en"
        )
        precondition(
            PeerlyLang.detectInitial(
                environment: ["REASON_NETWORK_HOME": langDir.path, "LANG": "zh_CN.UTF-8"],
                preferredLanguages: []
            ) == .zh,
            "POSIX LANG fallback must resolve Chinese locales to .zh"
        )
        try "language = \"zh\" # explicit\n".write(to: cfg, atomically: true, encoding: .utf8)
        precondition(
            PeerlyLang.detectInitial(
                environment: ["REASON_NETWORK_HOME": langDir.path, "PEERLY_LANG": "en"],
                preferredLanguages: ["en-US"]
            ) == .zh,
            "explicit config.toml language must win over PEERLY_LANG and OS locale"
        )
        print("PASS PeerlyLang.detectInitial matches src/i18n.rs rules")
    }
    #endif

    // After an update the app at this path is a new one: open that one in place of this.
    private func watchBundle() {
        bundleWatch = Timer.scheduledTimer(withTimeInterval: 5, repeats: true) { [weak self] _ in
            guard let self = self, !self.terminating, let now = self.bundleVersion(), now != self.openedVersion else { return }
            self.record("app updated; reopening")
            self.reopen()
        }
    }

    // One instance at a time (LSMultipleInstancesProhibited): the new one opens once this one has gone.
    private func reopen() {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/sh")
        process.arguments = ["-c", "while kill -0 \"$1\" 2>/dev/null; do sleep 0.2; done; exec /usr/bin/open \"$2\"",
                             "peerly-reopen", String(getpid()), Bundle.main.bundleURL.path]
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice
        try? process.run()
        NSApp.terminate(nil)
    }

    func applicationWillTerminate(_ notification: Notification) {
        terminating = true
        bundleWatch?.invalidate()
        settingsWatch?.invalidate()
        if let process = tray, process.isRunning {
            process.terminate()
            let deadline = Date().addingTimeInterval(4)
            while process.isRunning && Date() < deadline { Thread.sleep(forTimeInterval: 0.05) }
            if process.isRunning { kill(process.processIdentifier, SIGKILL) }
            process.waitUntilExit()
        }
        // A second launch must not remove the active instance's PID file.
        if lockFD >= 0 && log != nil {
            try? FileManager.default.removeItem(at: folder.appendingPathComponent("launcher.pid"))
        }
        record("launcher stopped")
        try? log?.close()
        if lockFD >= 0 { close(lockFD) }
    }
}

@main
struct PeerlyMain {
    static func main() {
        #if PEERLY_MESSAGE_LINK_TEST
        do { try PeerlyApp.checkMessageRouting() } catch { fatalError("message routing test failed") }
        #else
        let app = NSApplication.shared
        let delegate = PeerlyApp()
        app.delegate = delegate
        app.setActivationPolicy(.regular)
        app.mainMenu = PeerlyApp.buildMainMenu(delegate: delegate)
        app.run()
        #endif
    }
}
