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

final class AppDelegate: NSObject, NSApplicationDelegate, WKUIDelegate {
    private var statusItem: NSStatusItem!
    private var hudPanel: FloatingWavePanel!
    private var hudWebView: WKWebView!
    private var mainWindow: NSWindow?
    private var mainWebView: WKWebView?
    private var daemonProcess: Process?
    private var hotKeyRef: EventHotKeyRef?
    private var mouseTimer: Timer?
    private var hudFadedByHover = false
    private var childWindows: [String: NSWindow] = [:]

    private let baseURL = "http://127.0.0.1:3777"

    func applicationDidFinishLaunching(_ notification: Notification) {
        globalAppDelegate = self
        NSApp.setActivationPolicy(.accessory)
        NSApp.appearance = NSAppearance(named: .darkAqua)
        ensureDaemonRunning()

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

    private func toggleMainWindow() {
        if let win = mainWindow, win.isVisible && NSApp.isActive {
            win.orderOut(nil)
        } else {
            showFullWindow(hash: "")
        }
    }

    @objc private func openMainWindow() {
        showFullWindow(hash: "")
    }

    @objc private func openSettingsWindow() {
        showFullWindow(hash: "#settings-voice")
    }

    /// Triggered ONLY by Option+Space shortcut (or voice wake).
    /// If a voice model is installed & selected, launches the bottom-left floating wave;
    /// otherwise opens Settings -> Voice so the user can preview & select a voice first.
    func handleHandsFreeShortcut() {
        ensureDaemonRunning()
        if hudPanel.isVisible {
            hudWebView.evaluateJavaScript("window.stopHudVoice && window.stopHudVoice();", completionHandler: nil)
            hudPanel.orderOut(nil)
            hudFadedByHover = false
            hudPanel.ignoresMouseEvents = false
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

    private func showFloatingWave() {
        if let screenFrame = (NSScreen.main ?? NSScreen.screens.first)?.visibleFrame {
            hudPanel.setFrameOrigin(NSPoint(x: screenFrame.minX + 20, y: screenFrame.minY + 20))
        }
        hudPanel.alphaValue = 0.80
        hudPanel.orderFrontRegardless()
        let target = URL(string: "\(baseURL)/?hud=1")!
        if hudWebView.url == nil {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.2) { [weak self] in
                self?.hudWebView.load(URLRequest(url: target))
            }
        } else {
            hudWebView.evaluateJavaScript("window.startHudVoice && window.startHudVoice();", completionHandler: nil)
        }
    }

    private func setupFloatingWaveHUD() {
        let screenFrame = NSScreen.main?.visibleFrame ?? NSRect(x: 0, y: 0, width: 1440, height: 900)
        let width: CGFloat = 248
        let height: CGFloat = 68
        let rect = NSRect(
            x: screenFrame.minX + 20,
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
        hudPanel.alphaValue = 0.80

        let cfg = WKWebViewConfiguration()
        hudWebView = WKWebView(frame: NSRect(x: 0, y: 0, width: width, height: height), configuration: cfg)
        hudWebView.uiDelegate = self
        hudWebView.setValue(false, forKey: "drawsBackground")
        hudWebView.wantsLayer = true
        hudWebView.layer?.cornerRadius = 22
        hudWebView.layer?.masksToBounds = true
        hudPanel.contentView = hudWebView

        mouseTimer = Timer.scheduledTimer(withTimeInterval: 0.04, repeats: true) { [weak self] _ in
            self?.updateHoverFade()
        }
    }

    private func updateHoverFade() {
        guard hudPanel != nil, hudPanel.isVisible else { return }
        let mouseLoc = NSEvent.mouseLocation
        let inside = hudPanel.frame.insetBy(dx: -6, dy: -6).contains(mouseLoc)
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
                hudPanel.animator().alphaValue = 0.80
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

            let web = WKWebView(frame: win.contentView!.bounds, configuration: WKWebViewConfiguration())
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

        mainWindow?.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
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

    /// `window.open` from the chat page (Active agents, Library) becomes its own native window.
    func webView(
        _ webView: WKWebView,
        createWebViewWith configuration: WKWebViewConfiguration,
        for navigationAction: WKNavigationAction,
        windowFeatures: WKWindowFeatures
    ) -> WKWebView? {
        let key = navigationAction.request.url?.absoluteString ?? "window"
        if let existing = childWindows[key], existing.isVisible {
            existing.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
            return nil
        }
        let w = CGFloat(windowFeatures.width?.doubleValue ?? 460)
        let h = CGFloat(windowFeatures.height?.doubleValue ?? 580)
        let win = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: w, height: h),
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered,
            defer: false
        )
        win.title = key.contains("view=agents") ? "Active agents" : "Library"
        win.titlebarAppearsTransparent = true
        win.backgroundColor = NSColor(calibratedRed: 0.039, green: 0.039, blue: 0.047, alpha: 1.0)
        win.appearance = NSAppearance(named: .darkAqua)
        win.isReleasedWhenClosed = false
        let web = WKWebView(frame: NSRect(x: 0, y: 0, width: w, height: h), configuration: configuration)
        web.autoresizingMask = [.width, .height]
        web.uiDelegate = self
        web.setValue(false, forKey: "drawsBackground")
        win.contentView = web
        if let main = mainWindow {
            let f = main.frame
            win.setFrameOrigin(NSPoint(x: f.maxX + 12 > (NSScreen.main?.visibleFrame.maxX ?? 1600) - w ? f.minX - w - 12 : f.maxX + 12, y: f.maxY - h))
        } else {
            win.center()
        }
        childWindows[key] = win
        win.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
        return web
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
