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
        globalAppDelegate?.togglePopoverFromHotkey()
    }
    return noErr
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    private var statusItem: NSStatusItem!
    private let popover = NSPopover()
    private var daemonProcess: Process?
    private var hotKeyRef: EventHotKeyRef?
    private let daemonURL = URL(string: "http://127.0.0.1:3777")!

    func applicationDidFinishLaunching(_ notification: Notification) {
        globalAppDelegate = self
        NSApp.setActivationPolicy(.accessory)
        NSApp.appearance = NSAppearance(named: .darkAqua)
        ensureDaemonRunning()

        statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
        if let btn = statusItem.button {
            if let img = NSImage(systemSymbolName: "sparkles", accessibilityDescription: "Freewill") {
                img.isTemplate = true
                btn.image = img
            } else {
                btn.title = "FW"
            }
            btn.toolTip = "Freewill (Option+Space to summon, Right-click for menu)"
            btn.action = #selector(handleStatusClick(_:))
            btn.sendAction(on: [.leftMouseUp, .rightMouseUp])
            btn.target = self
        }

        let vc = WebPopoverController(url: daemonURL)
        popover.contentViewController = vc
        popover.behavior = .transient
        popover.appearance = NSAppearance(named: .darkAqua)
        popover.contentSize = NSSize(width: 460, height: 600)

        registerGlobalHotKey()
    }

    func applicationWillTerminate(_ notification: Notification) {
        if let hk = hotKeyRef {
            UnregisterEventHotKey(hk)
        }
        if let proc = daemonProcess, proc.isRunning {
            proc.terminate()
        }
    }

    @objc private func handleStatusClick(_ sender: NSStatusBarButton) {
        guard let event = NSApp.currentEvent else { return }
        if event.type == .rightMouseUp {
            let menu = NSMenu()
            menu.addItem(NSMenuItem(title: "Summon Freewill (⌥Space)", action: #selector(togglePopover), keyEquivalent: ""))
            menu.addItem(NSMenuItem(title: "Open in Browser", action: #selector(openBrowser), keyEquivalent: "o"))
            menu.addItem(NSMenuItem.separator())
            menu.addItem(NSMenuItem(title: "Quit Freewill", action: #selector(quitApp), keyEquivalent: "q"))
            statusItem.menu = menu
            statusItem.button?.performClick(nil)
            statusItem.menu = nil
        } else {
            togglePopover()
        }
    }

    func togglePopoverFromHotkey() {
        togglePopover()
    }

    @objc private func togglePopover() {
        guard let btn = statusItem.button else { return }
        if popover.isShown {
            popover.performClose(nil)
        } else {
            ensureDaemonRunning()
            popover.show(relativeTo: btn.bounds, of: btn, preferredEdge: .minY)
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
        let hotKeyID = EventHotKeyID(signature: OSType(0x46574C4C), id: 1) // 'FWLL'
        // Option + Space (kVK_Space = 49, optionKey = 2048)
        RegisterEventHotKey(
            UInt32(kVK_Space),
            UInt32(optionKey),
            hotKeyID,
            GetApplicationEventTarget(),
            0,
            &hotKeyRef
        )
    }

    @objc private func openBrowser() {
        NSWorkspace.shared.open(daemonURL)
    }

    @objc private func quitApp() {
        NSApp.terminate(nil)
    }

    private func ensureDaemonRunning() {
        let healthURL = URL(string: "http://127.0.0.1:3777/healthz")!
        var req = URLRequest(url: healthURL)
        req.timeoutInterval = 0.5
        let sem = DispatchSemaphore(value: 0)
        var alive = false
        URLSession.shared.dataTask(with: req) { _, resp, _ in
            if let http = resp as? HTTPURLResponse, http.statusCode == 200 {
                alive = true
            }
            sem.signal()
        }.resume()
        _ = sem.wait(timeout: .now() + 0.6)
        if alive { return }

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
    }
}

final class WebPopoverController: NSViewController, WKUIDelegate {
    private let targetURL: URL
    private var webView: WKWebView!

    init(url: URL) {
        self.targetURL = url
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) { fatalError() }

    override func loadView() {
        let cfg = WKWebViewConfiguration()
        webView = WKWebView(frame: NSRect(x: 0, y: 0, width: 460, height: 600), configuration: cfg)
        webView.uiDelegate = self
        webView.setValue(false, forKey: "drawsBackground")
        self.view = webView
    }

    override func viewWillAppear() {
        super.viewWillAppear()
        if webView.url == nil {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.3) { [weak self] in
                guard let self = self else { return }
                self.webView.load(URLRequest(url: self.targetURL))
            }
        }
    }

    // Automatically grant microphone capture permission inside Freewill's local HUD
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
