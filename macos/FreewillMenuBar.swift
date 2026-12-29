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

final class AppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate, WKUIDelegate, WKScriptMessageHandler {
    private var statusItem: NSStatusItem!
    private var hudPanel: FloatingWavePanel!
    private var hudWebView: WKWebView!
    private var mainWindow: NSWindow?
    private var mainWebView: WKWebView?
    private var daemonProcess: Process?
    private var hotKeyRef: EventHotKeyRef?
    private var mouseTimer: Timer?
    private var hudFadedByHover = false
    private var mainVoiceActive = false
    private var mainVoiceConvId = ""
    private var hudVoiceActive = false
    private var hudVoiceConvId = ""

    private let baseURL = "http://127.0.0.1:3777"

    func applicationDidFinishLaunching(_ notification: Notification) {
        globalAppDelegate = self
        NSApp.setActivationPolicy(.accessory)
        NSApp.appearance = NSAppearance(named: .darkAqua)
        ensureDaemonRunning()

        setupMainMenu()
        setupStatusItem()
        setupFloatingWaveHUD()
        registerGlobalHotKey()
    }

    func applicationWillTerminate(_ notification: Notification) {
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
            btn.toolTip = "freewill — Click for conversations, Option+Space for hands-free voice"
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
            menu.addItem(NSMenuItem(title: "Open freewill", action: #selector(openMainWindow), keyEquivalent: "o"))
            menu.addItem(NSMenuItem(title: "Settings...", action: #selector(openSettingsWindow), keyEquivalent: ","))
            menu.addItem(NSMenuItem.separator())
            menu.addItem(NSMenuItem(title: "Quit freewill", action: #selector(quitApp), keyEquivalent: "q"))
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
        showFullWindow(hash: "")
        return true
    }

    /// When voice is active in the conversation window and the user clicks outside,
    /// minimizes, or closes it, move voice to the bottom-right floating orb.
    private func handoffMainVoiceToFloatingOrb() {
        guard mainVoiceActive, !hudPanel.isVisible else { return }
        let cid = mainVoiceConvId
        mainVoiceActive = false
        mainWebView?.evaluateJavaScript("window.stopMainVoice && window.stopMainVoice(true);", completionHandler: nil)
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.14) { [weak self] in
            self?.showFloatingWave(resumeConvId: cid)
        }
    }

    /// When the conversation window becomes focused/open while the floating orb is running,
    /// hide the floating orb and bring voice right back into the conversation window!
    private func handoffFloatingOrbToMainWindow() {
        guard hudPanel != nil, (hudPanel.isVisible || hudVoiceActive) else { return }
        let cid = hudVoiceConvId
        hideFloatingWave(forHandoff: true)
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.14) { [weak self] in
            let jsArg = String(reflecting: cid)
            self?.mainWebView?.evaluateJavaScript("window.startMainVoice && window.startMainVoice(\(jsArg));", completionHandler: nil)
        }
    }

    func windowDidBecomeKey(_ notification: Notification) {
        if (notification.object as? NSWindow) === mainWindow {
            handoffFloatingOrbToMainWindow()
        }
    }

    func windowDidResignKey(_ notification: Notification) {
        if (notification.object as? NSWindow) === mainWindow {
            handoffMainVoiceToFloatingOrb()
        }
    }

    func windowDidMiniaturize(_ notification: Notification) {
        if (notification.object as? NSWindow) === mainWindow {
            handoffMainVoiceToFloatingOrb()
        }
    }

    /// Closing the window hides the Dock icon; Freewill keeps running in the menu bar.
    func windowWillClose(_ notification: Notification) {
        if (notification.object as? NSWindow) === mainWindow {
            handoffMainVoiceToFloatingOrb()
            NSApp.setActivationPolicy(.accessory)
        }
    }

    /// Minimal menu so the Dock app has Quit, and Cut/Copy/Paste work in the text fields.
    private func setupMainMenu() {
        let main = NSMenu()
        let appItem = NSMenuItem()
        main.addItem(appItem)
        let appMenu = NSMenu()
        appMenu.addItem(NSMenuItem(title: "Hide freewill", action: #selector(NSApplication.hide(_:)), keyEquivalent: "h"))
        appMenu.addItem(NSMenuItem.separator())
        appMenu.addItem(NSMenuItem(title: "Quit freewill", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q"))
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
        if let win = mainWindow, win.isVisible && NSApp.isActive {
            win.close()
        } else {
            showFullWindow(hash: "")
        }
    }

    @objc private func openMainWindow() {
        showFullWindow(hash: "")
    }

    @objc private func openSettingsWindow() {
        showFullWindow(hash: "#settings")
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
                    // If the conversation window is currently visible & focused, toggle voice right inside it;
                    // otherwise show the bottom-right floating orb!
                    if let win = self.mainWindow, win.isVisible && win.isKeyWindow {
                        self.mainWebView?.evaluateJavaScript("window.toggleMainVoice && window.toggleMainVoice();", completionHandler: nil)
                    } else {
                        self.showFloatingWave()
                    }
                } else {
                    self.showFullWindow(hash: "#settings-voice")
                }
            }
        }.resume()
    }

    private func showFloatingWave(resumeConvId: String = "") {
        // Never show floating orb while the conversation window is active & focused.
        if let win = mainWindow, win.isVisible && win.isKeyWindow {
            return
        }
        mainVoiceActive = false
        mainWebView?.evaluateJavaScript("window.stopMainVoice && window.stopMainVoice(true);", completionHandler: nil)
        if let screenFrame = (NSScreen.main ?? NSScreen.screens.first)?.visibleFrame {
            let panelW = hudPanel.frame.width
            hudPanel.setFrameOrigin(NSPoint(x: screenFrame.maxX - panelW - 20, y: screenFrame.minY + 20))
        }
        hudVoiceActive = true
        hudVoiceConvId = resumeConvId
        hudPanel.alphaValue = 0.96
        hudPanel.orderFrontRegardless()
        let query = resumeConvId.isEmpty ? "hud=1" : "hud=1&cid=\(resumeConvId)"
        let target = URL(string: "\(baseURL)/?\(query)")!
        if hudWebView.url == nil {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.12) { [weak self] in
                self?.hudWebView.load(URLRequest(url: target))
            }
        } else {
            let jsArg = String(reflecting: resumeConvId)
            hudWebView.evaluateJavaScript("window.startHudVoice && window.startHudVoice(\(jsArg));", completionHandler: nil)
        }
    }

    private func hideFloatingWave(forHandoff: Bool = false) {
        hudVoiceActive = false
        if hudPanel != nil && hudPanel.isVisible {
            let arg = forHandoff ? "true" : "false"
            hudWebView.evaluateJavaScript("window.stopHudVoice && window.stopHudVoice(\(arg));", completionHandler: nil)
            hudPanel.orderOut(nil)
            hudFadedByHover = false
            hudPanel.ignoresMouseEvents = false
        }
    }

    /// Receive voice handoff signals from either WKWebView so only one view owns the mic at a time.
    func userContentController(_ userContentController: WKUserContentController, didReceive message: WKScriptMessage) {
        guard message.name == "freewillVoice", let action = message.body as? String else { return }
        DispatchQueue.main.async { [weak self] in
            guard let self = self else { return }
            if action.hasPrefix("main-start") {
                let parts = action.split(separator: ":", maxSplits: 1)
                self.mainVoiceConvId = parts.count > 1 ? String(parts[1]) : ""
                self.mainVoiceActive = true
                self.hideFloatingWave(forHandoff: true)
            } else if action == "main-stop" {
                self.mainVoiceActive = false
            } else if action.hasPrefix("hud-start") {
                let parts = action.split(separator: ":", maxSplits: 1)
                if parts.count > 1 { self.hudVoiceConvId = String(parts[1]) }
                self.hudVoiceActive = true
                self.mainVoiceActive = false
                self.mainWebView?.evaluateJavaScript("window.stopMainVoice && window.stopMainVoice(true);", completionHandler: nil)
            } else if action == "hud-stop" {
                self.hideFloatingWave(forHandoff: false)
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
        cfg.userContentController = ucc
        return cfg
    }

    private func setupFloatingWaveHUD() {
        let screenFrame = NSScreen.main?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
        // Compact transparent bottom-right container: thin solid pill centered above 56px circular orb.
        let width: CGFloat = 212
        let height: CGFloat = 96
        let rect = NSRect(
            x: screenFrame.maxX - width - 20,
            y: screenFrame.minY + 20,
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
            win.title = "freewill"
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
        handoffFloatingOrbToMainWindow()
        DispatchQueue.main.async { [weak self] in
            self?.mainWindow?.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
            self?.handoffFloatingOrbToMainWindow()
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
        let bin = home.appendingPathComponent(".cargo/bin/freewill")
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

let app = NSApplication.shared
let delegate = AppDelegate()
app.delegate = delegate
app.run()
