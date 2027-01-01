import AppKit
import Carbon
import WebKit

private weak var globalAppDelegate: AppDelegate?

private func hotKeyHandler(
    nextHandler: EventHandlerCallRef?,
    event: EventRef?,
    userData: UnsafeMutableRawPointer?
) -> OSStatus {
    DispatchQueue.main.async {
        globalAppDelegate?.handleHandsFreeShortcut()
    }
    return noErr
}

/// Borderless, non-activating floating wave anchored at bottom-left.
/// Auto-fades to near-transparent + click-through on hover so nothing behind it is obscured.
final class FloatingWavePanel: NSPanel {
    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }
}

final class AppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate, WKUIDelegate, WKNavigationDelegate, WKScriptMessageHandler {
    private var statusItem: NSStatusItem!
    private var hudPanel: FloatingWavePanel!
    private var hudWebView: WKWebView!
    private var mainWindow: NSWindow?
    private var mainWebView: WKWebView?
    private var onboardingWindow: NSWindow?
    private var onboardingWebView: WKWebView?
    private var daemonProcess: Process?
    private var hotKeyRef: EventHotKeyRef?
    private var mouseTimer: Timer?
    private var hudFadedByHover = false
    private var hudVoiceActive = false
    private var hudConvId: String = ""
    private var orbPosition: String = "bottom-right"
    private let screenBridge = NativeScreenBridge()

    private let baseURL = "http://127.0.0.1:3777"

    func applicationDidFinishLaunching(_ notification: Notification) {
        globalAppDelegate = self
        NSApp.setActivationPolicy(.accessory)
        NSApp.appearance = NSAppearance(named: .darkAqua)
        screenBridge.start(port: 3778)
        ensureDaemonRunning()

        setupMainMenu()
        setupStatusItem()
        setupFloatingWaveHUD()
        registerGlobalHotKey()
    }

    func applicationWillTerminate(_ notification: Notification) {
        screenBridge.stop()
        mouseTimer?.invalidate()
        if let hk = hotKeyRef {
            UnregisterEventHotKey(hk)
        }
        if let proc = daemonProcess, proc.isRunning {
            proc.terminate()
        }
    }

    /// The Freewill mark: two crossing ribbons, drawn as a template image so macOS tints it
    /// for light/dark menu bars and highlight states.
    private static func makeStatusImage() -> NSImage {
        let size = NSSize(width: 21, height: 15)
        let img = NSImage(size: size, flipped: false) { rect in
            NSColor.black.setStroke()
            let layers: [(phase: Double, alpha: CGFloat)] = [(0, 1.0), (Double.pi, 0.5)]
            for layer in layers {
                let path = NSBezierPath()
                path.lineWidth = 1.7
                path.lineCapStyle = .round
                path.lineJoinStyle = .round
                let steps = 40
                for i in 0...steps {
                    let u = Double(i) / Double(steps)
                    let x = 1.5 + u * (rect.width - 3)
                    let envelope = sin(Double.pi * u)
                    let y = rect.height / 2 + CGFloat(sin(u * Double.pi * 2 + layer.phase) * envelope) * (rect.height / 2 - 2)
                    if i == 0 { path.move(to: NSPoint(x: x, y: y)) } else { path.line(to: NSPoint(x: x, y: y)) }
                }
                NSColor.black.withAlphaComponent(layer.alpha).setStroke()
                path.stroke()
            }
            return true
        }
        img.isTemplate = true
        return img
    }

    private func setupStatusItem() {
        statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        if let btn = statusItem.button {
            btn.image = Self.makeStatusImage()
            btn.toolTip = "Freewill — Click for conversations, Option+Space for hands-free voice"
            btn.action = #selector(handleStatusBarClick(_:))
            btn.sendAction(on: [.leftMouseUp, .rightMouseUp])
            btn.target = self
        }
    }

    @objc private func handleStatusBarClick(_ sender: NSStatusBarButton) {
        guard let event = NSApp.currentEvent else {
            toggleMainWindow()
            return
        }
        if event.type == .rightMouseUp {
            let menu = NSMenu()
            menu.addItem(NSMenuItem(title: "Open Freewill", action: #selector(openMainWindow), keyEquivalent: "o"))
            menu.addItem(NSMenuItem(title: "Settings...", action: #selector(openSettingsWindow), keyEquivalent: ","))
            menu.addItem(NSMenuItem.separator())
            menu.addItem(NSMenuItem(title: "Quit Freewill", action: #selector(quitApp), keyEquivalent: "q"))
            statusItem.menu = menu
            statusItem.button?.performClick(nil)
            statusItem.menu = nil
        } else {
            toggleMainWindow()
        }
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }

    /// Clicking the Dock icon while the window is hidden brings it back.
    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        if let ob = onboardingWindow, ob.isVisible {
            ob.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
            return true
        }
        openOrOnboardMainWindow()
        return true
    }

    /// Closing the window hides the Dock icon; Freewill keeps running in the menu bar.
    /// Floating voice orb stays completely independent on top of all windows.
    func windowWillClose(_ notification: Notification) {
        let closed = notification.object as? NSWindow
        let otherVisible = (closed === mainWindow ? onboardingWindow?.isVisible : mainWindow?.isVisible) ?? false
        if !otherVisible {
            NSApp.setActivationPolicy(.accessory)
        }
    }

    /// Minimal menu so the Dock app has Quit, and Cut/Copy/Paste work in the text fields.
    private func setupMainMenu() {
        let main = NSMenu()
        let appItem = NSMenuItem()
        main.addItem(appItem)
        let appMenu = NSMenu()
        appMenu.addItem(NSMenuItem(title: "Hide Freewill", action: #selector(NSApplication.hide(_:)), keyEquivalent: "h"))
        appMenu.addItem(NSMenuItem.separator())
        appMenu.addItem(NSMenuItem(title: "Quit Freewill", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q"))
        appItem.submenu = appMenu

        let editItem = NSMenuItem()
        main.addItem(editItem)
        let edit = NSMenu(title: "Edit")
        edit.addItem(NSMenuItem(title: "Undo", action: Selector(("undo:")), keyEquivalent: "z"))
        edit.addItem(NSMenuItem(title: "Redo", action: Selector(("redo:")), keyEquivalent: "Z"))
        edit.addItem(NSMenuItem.separator())
        edit.addItem(NSMenuItem(title: "Cut", action: #selector(NSText.cut(_:)), keyEquivalent: "x"))
        edit.addItem(NSMenuItem(title: "Copy", action: #selector(NSText.copy(_:)), keyEquivalent: "c"))
        edit.addItem(NSMenuItem(title: "Paste", action: #selector(NSText.paste(_:)), keyEquivalent: "v"))
        edit.addItem(NSMenuItem(title: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a"))
        editItem.submenu = edit

        let windowItem = NSMenuItem()
        main.addItem(windowItem)
        let windowMenu = NSMenu(title: "Window")
        windowMenu.addItem(NSMenuItem(title: "Close", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w"))
        windowMenu.addItem(NSMenuItem(title: "Minimize", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m"))
        windowItem.submenu = windowMenu
        NSApp.mainMenu = main
    }

    private func toggleMainWindow() {
        if let ob = onboardingWindow, ob.isVisible {
            if NSApp.isActive && ob.isKeyWindow {
                ob.close()
            } else {
                ob.makeKeyAndOrderFront(nil)
                NSApp.activate(ignoringOtherApps: true)
            }
            return
        }
        if let win = mainWindow, win.isVisible && NSApp.isActive {
            win.close()
        } else {
            openOrOnboardMainWindow()
        }
    }

    @objc private func openMainWindow() {
        openOrOnboardMainWindow()
    }

    @objc private func openSettingsWindow() {
        onboardingWindow?.orderOut(nil)
        showFullWindow(hash: "#settings")
    }

    /// Opens the standalone Onboarding card window on first run; otherwise opens the main conversation window.
    private func openOrOnboardMainWindow() {
        ensureDaemonRunning()
        if mainWindow != nil {
            showFullWindow(hash: "")
            return
        }
        guard let url = URL(string: "\(baseURL)/api/runtime") else {
            showFullWindow(hash: "")
            return
        }
        var req = URLRequest(url: url)
        req.timeoutInterval = 1.0
        URLSession.shared.dataTask(with: req) { [weak self] data, _, _ in
            guard let self = self else { return }
            var onboarded = true
            if let data = data,
               let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               let ob = obj["onboarded"] as? Bool {
                onboarded = ob
            }
            DispatchQueue.main.async {
                if onboarded {
                    self.showFullWindow(hash: "")
                } else {
                    self.showOnboardingWindow(step: 1)
                }
            }
        }.resume()
    }

    /// Triggered ONLY by Option+Space shortcut (or voice wake).
    /// If a voice model is installed & selected, launches the bottom-left floating wave;
    /// otherwise opens Settings -> Voice so the user can preview & select a voice first.
    func handleHandsFreeShortcut() {
        ensureDaemonRunning()
        if hudPanel.isVisible {
            hideFloatingWave()
            return
        }

        guard let url = URL(string: "\(baseURL)/api/runtime") else { return }
        URLSession.shared.dataTask(with: url) { [weak self] data, _, _ in
            guard let self = self else { return }
            var voiceReady = false
            if let data = data,
               let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               let voiceId = obj["voice_id"] as? String,
               !voiceId.isEmpty,
               let voices = obj["voices"] as? [[String: Any]] {
                voiceReady = voices.contains { ($0["id"] as? String) == voiceId && (($0["installed"] as? Bool) == true) }
            }

            DispatchQueue.main.async {
                if voiceReady {
                    self.showFloatingWave()
                } else {
                    self.showFullWindow(hash: "#settings-voice")
                }
            }
        }.resume()
    }

    private func positionHudPanel(animated: Bool = false) {
        guard hudPanel != nil else { return }
        let screenFrame = (NSScreen.main ?? NSScreen.screens.first)?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
        let panelW = hudPanel.frame.width
        let panelH = hudPanel.frame.height
        let margin: CGFloat = 12
        let x: CGFloat
        let y: CGFloat
        switch orbPosition {
        case "bottom-left":
            x = screenFrame.minX + margin
            y = screenFrame.minY + margin
        case "top-right":
            x = screenFrame.maxX - panelW - margin
            y = screenFrame.maxY - panelH - margin
        case "top-left":
            x = screenFrame.minX + margin
            y = screenFrame.maxY - panelH - margin
        default: // bottom-right
            x = screenFrame.maxX - panelW - margin
            y = screenFrame.minY + margin
        }
        let origin = NSPoint(x: x, y: y)
        if animated {
            NSAnimationContext.runAnimationGroup { ctx in
                ctx.duration = 0.24
                hudPanel.animator().setFrameOrigin(origin)
            }
        } else {
            hudPanel.setFrameOrigin(origin)
        }
        let jsPos = String(reflecting: orbPosition)
        hudWebView?.evaluateJavaScript("window.setHudCorner && window.setHudCorner(\(jsPos));", completionHandler: nil)
    }

    private func syncOrbPositionFromRuntime() {
        guard let url = URL(string: "\(baseURL)/api/runtime") else { return }
        var req = URLRequest(url: url)
        req.timeoutInterval = 1.0
        URLSession.shared.dataTask(with: req) { [weak self] data, _, _ in
            guard let self = self, let data = data,
                  let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                  let pos = obj["orb_position"] as? String, !pos.isEmpty else { return }
            DispatchQueue.main.async {
                if self.orbPosition != pos {
                    self.orbPosition = pos
                    self.positionHudPanel(animated: self.hudPanel?.isVisible ?? false)
                }
            }
        }.resume()
    }

    private func showFloatingWave(resumeConvId: String = "") {
        positionHudPanel(animated: false)
        syncOrbPositionFromRuntime()
        hudVoiceActive = true
        hudConvId = resumeConvId
        hudPanel.alphaValue = 0.96
        hudPanel.orderFrontRegardless()
        let jsCid = String(reflecting: hudConvId)
        mainWebView?.evaluateJavaScript("window.setMainVoiceIndicator && window.setMainVoiceIndicator(true, \(jsCid));", completionHandler: nil)
        let query = resumeConvId.isEmpty ? "hud=1&pos=\(orbPosition)" : "hud=1&cid=\(resumeConvId)&pos=\(orbPosition)"
        let target = URL(string: "\(baseURL)/?\(query)")!
        if hudWebView.url == nil {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.12) { [weak self] in
                self?.hudWebView.load(URLRequest(url: target))
            }
        } else {
            hudWebView.evaluateJavaScript("window.startHudVoice && window.startHudVoice(\(jsCid));", completionHandler: nil)
        }
    }

    private func hideFloatingWave() {
        hudVoiceActive = false
        hudConvId = ""
        mainWebView?.evaluateJavaScript("window.setMainVoiceIndicator && window.setMainVoiceIndicator(false, \"\");", completionHandler: nil)
        if hudPanel != nil && hudPanel.isVisible {
            hudWebView.evaluateJavaScript("window.stopHudVoice && window.stopHudVoice();", completionHandler: nil)
            hudPanel.orderOut(nil)
            hudFadedByHover = false
            hudPanel.ignoresMouseEvents = false
        }
    }

    /// Single-orb voice controller & standalone window bridge.
    func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
        if message.name == "freewillWindow", let action = message.body as? String {
            DispatchQueue.main.async { [weak self] in
                guard let self = self else { return }
                if action.hasPrefix("openOnboarding") {
                    let parts = action.split(separator: ":", maxSplits: 1)
                    let step = parts.count > 1 ? (Int(parts[1]) ?? 1) : 1
                    self.showOnboardingWindow(step: step)
                } else if action == "launchMain" {
                    self.onboardingWindow?.orderOut(nil)
                    self.showFullWindow(hash: "")
                    self.mainWebView?.evaluateJavaScript("window.refreshAfterOnboarding && window.refreshAfterOnboarding();", completionHandler: nil)
                } else if action.hasPrefix("orb-pos:") {
                    let pos = String(action.dropFirst("orb-pos:".count))
                    if !pos.isEmpty {
                        self.orbPosition = pos
                        self.positionHudPanel(animated: self.hudPanel?.isVisible ?? false)
                    }
                } else if action == "closeOnboarding" {
                    self.onboardingWindow?.orderOut(nil)
                    if self.mainWindow != nil {
                        self.showFullWindow(hash: "")
                    } else {
                        NSApp.setActivationPolicy(.accessory)
                    }
                }
            }
            return
        }
        guard message.name == "freewillVoice", let action = message.body as? String else { return }
        DispatchQueue.main.async { [weak self] in
            guard let self = self else { return }
            if action.hasPrefix("toggle-hud") {
                let parts = action.split(separator: ":", maxSplits: 1)
                let cid = parts.count > 1 ? String(parts[1]) : ""
                if self.hudPanel != nil && self.hudPanel.isVisible {
                    // Clicking the wave button on the SAME conversation stops the orb;
                    // clicking it on a DIFFERENT conversation restarts/switches the orb into that conversation!
                    if cid == self.hudConvId {
                        self.hideFloatingWave()
                    } else {
                        self.showFloatingWave(resumeConvId: cid)
                    }
                } else {
                    self.showFloatingWave(resumeConvId: cid)
                }
            } else if action == "hud-stop" {
                self.hideFloatingWave()
            } else if action.hasPrefix("hud-conv:") {
                let cid = String(action.dropFirst("hud-conv:".count))
                self.hudConvId = cid
                if self.hudVoiceActive {
                    let jsCid = String(reflecting: cid)
                    self.mainWebView?.evaluateJavaScript("window.setMainVoiceIndicator && window.setMainVoiceIndicator(true, \(jsCid));", completionHandler: nil)
                }
            } else if action.hasPrefix("hud-start") {
                let parts = action.split(separator: ":", maxSplits: 1)
                let cid = parts.count > 1 ? String(parts[1]) : ""
                self.hudVoiceActive = true
                if !cid.isEmpty { self.hudConvId = cid }
                let jsCid = String(reflecting: self.hudConvId)
                self.mainWebView?.evaluateJavaScript("window.setMainVoiceIndicator && window.setMainVoiceIndicator(true, \(jsCid));", completionHandler: nil)
            }
        }
    }

    private func makeWebConfig() -> WKWebViewConfiguration {
        let cfg = WKWebViewConfiguration()
        // Allow AudioContext + TTS playback in both the non-activating floating HUD and main chat window
        // without requiring a separate click gesture inside the WebView.
        cfg.mediaTypesRequiringUserActionForPlayback = []
        let ucc = WKUserContentController()
        ucc.add(self, name: "freewillVoice")
        ucc.add(self, name: "freewillWindow")
        cfg.userContentController = ucc
        return cfg
    }

    /// Standalone fixed-axis Onboarding card window — completely separate from the conversation window.
    private func showOnboardingWindow(step: Int = 1) {
        ensureDaemonRunning()
        mainWindow?.orderOut(nil)
        if onboardingWindow == nil {
            let win = NSWindow(
                contentRect: NSRect(x: 0, y: 0, width: 480, height: 500),
                styleMask: [.titled, .closable, .fullSizeContentView],
                backing: .buffered,
                defer: false
            )
            win.title = "Freewill"
            win.titleVisibility = .hidden
            win.titlebarAppearsTransparent = true
            win.standardWindowButton(.closeButton)?.isHidden = true
            win.standardWindowButton(.miniaturizeButton)?.isHidden = true
            win.standardWindowButton(.zoomButton)?.isHidden = true
            win.isMovableByWindowBackground = true
            win.backgroundColor = NSColor(calibratedRed: 0.075, green: 0.075, blue: 0.090, alpha: 1.0)
            win.appearance = NSAppearance(named: .darkAqua)
            win.center()
            win.isReleasedWhenClosed = false
            win.delegate = self

            let web = WKWebView(frame: win.contentView!.bounds, configuration: makeWebConfig())
            web.autoresizingMask = [.width, .height]
            web.uiDelegate = self
            web.navigationDelegate = self
            web.setValue(false, forKey: "drawsBackground")
            win.contentView = web

            onboardingWindow = win
            onboardingWebView = web
        }
        let target = URL(string: "\(baseURL)/?onboarding=1&win=1&step=\(max(1, min(6, step)))")!
        onboardingWebView?.load(URLRequest(url: target))

        NSApp.setActivationPolicy(.regular)
        if let iconPath = Bundle.main.path(forResource: "AppIcon", ofType: "icns"),
           let icon = NSImage(contentsOfFile: iconPath) {
            NSApp.applicationIconImage = icon
        }
        onboardingWindow?.center()
        onboardingWindow?.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
    }

    private func setupFloatingWaveHUD() {
        let screenFrame = NSScreen.main?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
        // Compact pill-less floating orb container anchored tight to the chosen corner.
        let width: CGFloat = 240
        let height: CGFloat = 76
        let rect = NSRect(
            x: screenFrame.maxX - width - 12,
            y: screenFrame.minY + 12,
            width: width,
            height: height
        )

        hudPanel = FloatingWavePanel(
            contentRect: rect,
            styleMask: [.borderless, .nonactivatingPanel],
            backing: .buffered,
            defer: false
        )
        hudPanel.level = .floating
        hudPanel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary]
        hudPanel.isOpaque = false
        hudPanel.backgroundColor = .clear
        hudPanel.hasShadow = false
        hudPanel.alphaValue = 0.96

        let cfg = makeWebConfig()
        hudWebView = WKWebView(frame: NSRect(x: 0, y: 0, width: width, height: height), configuration: cfg)
        hudWebView.uiDelegate = self
        hudWebView.setValue(false, forKey: "drawsBackground")
        hudPanel.contentView = hudWebView

        mouseTimer = Timer.scheduledTimer(withTimeInterval: 0.04, repeats: true) { [weak self] _ in
            self?.updateHoverFade()
        }
    }

    private func updateHoverFade() {
        guard hudPanel != nil, hudPanel.isVisible else { return }
        let mouseLoc = NSEvent.mouseLocation
        let inside = hudPanel.frame.insetBy(dx: -4, dy: -4).contains(mouseLoc)
        if inside && !hudFadedByHover {
            hudFadedByHover = true
            hudPanel.ignoresMouseEvents = true
            NSAnimationContext.runAnimationGroup { ctx in
                ctx.duration = 0.18
                hudPanel.animator().alphaValue = 0.14
            }
        } else if !inside && hudFadedByHover {
            hudFadedByHover = false
            hudPanel.ignoresMouseEvents = false
            NSAnimationContext.runAnimationGroup { ctx in
                ctx.duration = 0.22
                hudPanel.animator().alphaValue = 0.96
            }
        }
    }

    private func showFullWindow(hash: String) {
        ensureDaemonRunning()
        if mainWindow == nil {
            let win = NSWindow(
                contentRect: NSRect(x: 0, y: 0, width: 980, height: 680),
                styleMask: [.titled, .closable, .miniaturizable, .resizable],
                backing: .buffered,
                defer: false
            )
            win.title = "Freewill"
            win.titleVisibility = .hidden
            win.titlebarAppearsTransparent = true
            win.backgroundColor = NSColor(calibratedRed: 0.039, green: 0.039, blue: 0.047, alpha: 1.0)
            win.appearance = NSAppearance(named: .darkAqua)
            win.center()
            win.isReleasedWhenClosed = false
            win.delegate = self

            let web = WKWebView(frame: win.contentView!.bounds, configuration: makeWebConfig())
            web.autoresizingMask = [.width, .height]
            web.uiDelegate = self
            web.navigationDelegate = self
            web.setValue(false, forKey: "drawsBackground")
            win.contentView = web

            mainWindow = win
            mainWebView = web
            let url = URL(string: "\(baseURL)/\(hash)")!
            web.load(URLRequest(url: url))
        } else if !hash.isEmpty {
            mainWebView?.evaluateJavaScript("window.handleAppHash && window.handleAppHash(\(String(reflecting: hash)));", completionHandler: nil)
        }

        NSApp.setActivationPolicy(.regular)
        if let iconPath = Bundle.main.path(forResource: "AppIcon", ofType: "icns"),
           let icon = NSImage(contentsOfFile: iconPath) {
            NSApp.applicationIconImage = icon
        }
        mainWindow?.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
        DispatchQueue.main.async { [weak self] in
            self?.mainWindow?.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
        }
    }

    private func registerGlobalHotKey() {
        var eventType = EventTypeSpec(
            eventClass: OSType(kEventClassKeyboard),
            eventKind: UInt32(kEventHotKeyPressed)
        )
        InstallEventHandler(
            GetApplicationEventTarget(),
            hotKeyHandler,
            1,
            &eventType,
            nil,
            nil
        )
        let hotKeyID = EventHotKeyID(signature: OSType(0x46574C4C), id: 1)
        RegisterEventHotKey(
            UInt32(kVK_Space),
            UInt32(optionKey),
            hotKeyID,
            GetApplicationEventTarget(),
            0,
            &hotKeyRef
        )
    }

    @objc private func quitApp() {
        NSApp.terminate(nil)
    }

    private func isDaemonHealthy() -> Bool {
        let healthURL = URL(string: "\(baseURL)/healthz")!
        var req = URLRequest(url: healthURL)
        req.timeoutInterval = 0.35
        let sem = DispatchSemaphore(value: 0)
        var alive = false
        URLSession.shared.dataTask(with: req) { _, resp, _ in
            if let http = resp as? HTTPURLResponse, http.statusCode == 200 {
                alive = true
            }
            sem.signal()
        }.resume()
        _ = sem.wait(timeout: .now() + 0.4)
        return alive
    }

    private func ensureDaemonRunning() {
        if isDaemonHealthy() { return }

        let home = FileManager.default.homeDirectoryForCurrentUser
        let bundled = Bundle.main.bundleURL.appendingPathComponent("Contents/MacOS/freewill-daemon")
        let fallback = home.appendingPathComponent(".cargo/bin/freewill")
        let bin = FileManager.default.isExecutableFile(atPath: bundled.path) ? bundled : fallback
        guard FileManager.default.isExecutableFile(atPath: bin.path) else { return }

        let proc = Process()
        proc.executableURL = bin
        proc.arguments = ["serve"]
        var env = ProcessInfo.processInfo.environment
        let extraPath = "/opt/homebrew/bin:/usr/local/bin:\(home.appendingPathComponent(".cargo/bin").path)"
        env["PATH"] = "\(extraPath):\(env["PATH"] ?? "/usr/bin:/bin")"
        proc.environment = env
        try? proc.run()
        daemonProcess = proc

        for _ in 0..<25 {
            if isDaemonHealthy() { break }
            Thread.sleep(forTimeInterval: 0.06)
        }
    }

    func webView(
        _ webView: WKWebView,
        createWebViewWith configuration: WKWebViewConfiguration,
        for navigationAction: WKNavigationAction,
        windowFeatures: WKWindowFeatures
    ) -> WKWebView? {
        if let url = navigationAction.request.url {
            NSWorkspace.shared.open(url)
        }
        return nil
    }

    func webView(
        _ webView: WKWebView,
        decidePolicyFor navigationAction: WKNavigationAction,
        decisionHandler: @escaping (WKNavigationActionPolicy) -> Void
    ) {
        if let url = navigationAction.request.url,
           let host = url.host,
           host != "127.0.0.1" && host != "localhost",
           (url.scheme == "https" || url.scheme == "http") {
            NSWorkspace.shared.open(url)
            decisionHandler(.cancel)
            return
        }
        decisionHandler(.allow)
    }

    func webView(
        _ webView: WKWebView,
        requestMediaCapturePermissionFor origin: WKSecurityOrigin,
        initiatedByFrame frame: WKFrameInfo,
        type: WKMediaCaptureType,
        decisionHandler: @escaping (WKPermissionDecision) -> Void
    ) {
        if origin.host == "127.0.0.1" || origin.host == "localhost" {
            decisionHandler(.grant)
        } else {
            decisionHandler(.prompt)
        }
    }
}

@main
struct FreewillAppMain {
    static func main() {
        let app = NSApplication.shared
        let delegate = AppDelegate()
        app.delegate = delegate
        app.run()
    }
}
