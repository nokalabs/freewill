import AppKit
import WebKit

final class AppDelegate: NSObject, NSApplicationDelegate {
    private var statusItem: NSStatusItem!
    private let popover = NSPopover()
    private var daemonProcess: Process?
    private let daemonURL = URL(string: "http://127.0.0.1:3777")!

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.setActivationPolicy(.accessory)
        ensureDaemonRunning()

        statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        if let btn = statusItem.button {
            btn.title = "✦"
            btn.toolTip = "Freewill Autopilot (Click to open, Right-click for menu)"
            btn.action = #selector(handleStatusClick(_:))
            btn.sendAction(on: [.leftMouseUp, .rightMouseUp])
            btn.target = self
        }

        let vc = WebPopoverController(url: daemonURL)
        popover.contentViewController = vc
        popover.behavior = .transient
        popover.contentSize = NSSize(width: 780, height: 560)
    }

    func applicationWillTerminate(_ notification: Notification) {
        if let proc = daemonProcess, proc.isRunning {
            proc.terminate()
        }
    }

    @objc private func handleStatusClick(_ sender: NSStatusBarButton) {
        guard let event = NSApp.currentEvent else { return }
        if event.type == .rightMouseUp {
            let menu = NSMenu()
            menu.addItem(NSMenuItem(title: "Toggle Freewill", action: #selector(togglePopover), keyEquivalent: ""))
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

    @objc private func togglePopover() {
        guard let btn = statusItem.button else { return }
        if popover.isShown {
            popover.performClose(nil)
        } else {
            popover.show(relativeTo: btn.bounds, of: btn, preferredEdge: .minY)
            NSApp.activate(ignoringOtherApps: true)
        }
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
        req.timeoutInterval = 0.6
        let sem = DispatchSemaphore(value: 0)
        var alive = false
        URLSession.shared.dataTask(with: req) { _, resp, _ in
            if let http = resp as? HTTPURLResponse, http.statusCode == 200 {
                alive = true
            }
            sem.signal()
        }.resume()
        _ = sem.wait(timeout: .now() + 0.8)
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

final class WebPopoverController: NSViewController {
    private let targetURL: URL
    private var webView: WKWebView!

    init(url: URL) {
        self.targetURL = url
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) { fatalError() }

    override func loadView() {
        let cfg = WKWebViewConfiguration()
        webView = WKWebView(frame: NSRect(x: 0, y: 0, width: 780, height: 560), configuration: cfg)
        self.view = webView
    }

    override func viewWillAppear() {
        super.viewWillAppear()
        if webView.url == nil {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) { [weak self] in
                guard let self = self else { return }
                self.webView.load(URLRequest(url: self.targetURL))
            }
        }
    }
}

let app = NSApplication.shared
let delegate = AppDelegate()
app.delegate = delegate
app.run()
