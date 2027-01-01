import AppKit
import ApplicationServices
import AVFoundation
import CoreGraphics
import Foundation
import Network
import ScreenCaptureKit
import Vision

/// In-process macOS ScreenCaptureKit + Vision OCR + Accessibility cursor/keyboard bridge.
/// Runs inside `Freewill.app/Contents/MacOS/freewill` on `127.0.0.1:3778` so ONE single
/// signed macOS app owns Screen Recording, Accessibility, and Microphone permissions.
final class NativeScreenBridge {
    private struct ScreenElement {
        let id: String
        let source: String // "ax" | "ocr"
        let role: String
        let label: String
        let frame: CGRect // Quartz logical screen points (top-left origin)
        let axElement: AXUIElement?
    }

    private var listener: NWListener?
    private let queue = DispatchQueue(label: "com.nokalabs.freewill.native-bridge", qos: .userInitiated)
    private let elementsLock = NSLock()
    private var lastElements: [String: ScreenElement] = [:]
    private var lastDisplayBounds: CGRect = CGRect(x: 0, y: 0, width: 1440, height: 900)

    func start(port: UInt16 = 3778) {
        let params = NWParameters.tcp
        params.requiredLocalEndpoint = NWEndpoint.hostPort(host: "127.0.0.1", port: NWEndpoint.Port(rawValue: port)!)
        guard let lst = try? NWListener(using: params) else { return }
        lst.newConnectionHandler = { [weak self] conn in
            self?.handleConnection(conn)
        }
        lst.start(queue: queue)
        listener = lst
    }

    func stop() {
        listener?.cancel()
        listener = nil
    }

    private func handleConnection(_ conn: NWConnection) {
        conn.start(queue: queue)
        conn.receive(minimumIncompleteLength: 1, maximumLength: 65536) { [weak self] data, _, _, _ in
            guard let self = self, let data = data, let raw = String(data: data, encoding: .utf8) else {
                conn.cancel()
                return
            }
            let parts = raw.components(separatedBy: "\r\n\r\n")
            let headLines = (parts.first ?? "").components(separatedBy: "\r\n")
            let reqLine = (headLines.first ?? "").split(separator: " ")
            let method = reqLine.count > 0 ? String(reqLine[0]) : "GET"
            let path = reqLine.count > 1 ? String(reqLine[1]) : "/"
            let bodyStr = parts.count > 1 ? parts.dropFirst().joined(separator: "\r\n\r\n") : ""

            self.route(method: method, path: path, body: bodyStr) { status, contentType, payload in
                let header = "HTTP/1.1 \(status)\r\nContent-Type: \(contentType)\r\nContent-Length: \(payload.count)\r\nConnection: close\r\n\r\n"
                var full = Data(header.utf8)
                full.append(payload)
                conn.send(content: full, completion: .contentProcessed { _ in
                    conn.cancel()
                })
            }
        }
    }

    private func route(
        method: String,
        path: String,
        body: String,
        replyData: @escaping (String, String, Data) -> Void
    ) {
        let reply: (String, String, String) -> Void = { status, ct, text in
            replyData(status, ct, text.data(using: .utf8) ?? Data())
        }
        if path == "/status" {
            let payload = currentPermissionsPayload()
            reply("200 OK", "application/json", jsonEncode(payload))
            return
        }

        if path == "/grant" && method == "POST" {
            let obj = (try? JSONSerialization.jsonObject(with: Data(body.utf8)) as? [String: Any]) ?? [:]
            let kind = (obj["kind"] as? String) ?? "accessibility"
            requestMacPermission(kind: kind) { payload in
                reply("200 OK", "application/json", self.jsonEncode(payload))
            }
            return
        }

        if path == "/screen-elements" || path.hasPrefix("/screen-elements?") {
            var query: String? = nil
            if let qIdx = path.firstIndex(of: "?") {
                let qs = String(path[path.index(after: qIdx)...])
                for pair in qs.split(separator: "&") {
                    let kv = pair.split(separator: "=", maxSplits: 1)
                    if kv.count == 2 && kv[0] == "query" {
                        query = String(kv[1]).removingPercentEncoding?.trimmingCharacters(in: .whitespacesAndNewlines)
                    }
                }
            }
            captureAndInspectScreen(query: query) { ok, text in
                reply(ok ? "200 OK" : "403 Forbidden", "text/plain; charset=utf-8", text)
            }
            return
        }

        if path == "/screen-preview" && method == "POST" {
            let obj = (try? JSONSerialization.jsonObject(with: Data(body.utf8)) as? [String: Any]) ?? [:]
            captureElementPreview(obj) { ok, payload in
                reply(ok ? "200 OK" : "400 Bad Request", "application/json; charset=utf-8", payload)
            }
            return
        }

        if path == "/screenshot" {
            captureScreenshotPNG { pngData in
                guard let png = pngData else {
                    reply("403 Forbidden", "text/plain", "Screen Recording permission required")
                    return
                }
                replyData("200 OK", "image/png", png)
            }
            return
        }

        if path == "/act" && method == "POST" {
            let obj = (try? JSONSerialization.jsonObject(with: Data(body.utf8)) as? [String: Any]) ?? [:]
            let (ok, msg) = executeAction(obj)
            reply(ok ? "200 OK" : "400 Bad Request", "text/plain; charset=utf-8", msg)
            return
        }

        if path == "/dictate" && method == "POST" {
            let obj = (try? JSONSerialization.jsonObject(with: Data(body.utf8)) as? [String: Any]) ?? [:]
            let (ok, payload) = executeDictate(obj)
            reply(ok ? "200 OK" : "400 Bad Request", "application/json; charset=utf-8", payload)
            return
        }

        reply("404 Not Found", "text/plain", "Not found")
    }

    /// Exact Quartz global logical bounds of the given display (top-left origin, 1:1 with CGEvent & AXUIElement).
    private func displayBounds(for displayID: CGDirectDisplayID) -> CGRect {
        let b = CGDisplayBounds(displayID)
        return (b.width > 0 && b.height > 0) ? b : CGRect(x: 0, y: 0, width: 1440, height: 900)
    }

    private func mainDisplayBounds() -> CGRect {
        return displayBounds(for: CGMainDisplayID())
    }

    /// Resolves which display currently contains a Quartz logical point (supports negative/multi-monitor coordinates).
    private func displayID(containing point: CGPoint) -> CGDirectDisplayID {
        var did: CGDirectDisplayID = CGMainDisplayID()
        var count: UInt32 = 0
        if CGGetDisplaysWithPoint(point, 1, &did, &count) == .success && count > 0 {
            return did
        }
        return CGMainDisplayID()
    }

    /// Resolves the display owning the frontmost app's focused window (falling back to cursor's display, then main).
    private func activeWindowDisplayID() -> CGDirectDisplayID {
        if isAccessibilityTrusted(prompt: false) {
            var frontPid: pid_t = 0
            DispatchQueue.main.sync {
                frontPid = NSWorkspace.shared.frontmostApplication?.processIdentifier ?? 0
            }
            if frontPid > 0 {
                let axApp = AXUIElementCreateApplication(frontPid)
                var winRef: CFTypeRef?
                if AXUIElementCopyAttributeValue(axApp, kAXFocusedWindowAttribute as CFString, &winRef) == .success,
                   let win = winRef,
                   let frame = liveAXFrame(win as! AXUIElement) {
                    return displayID(containing: CGPoint(x: frame.midX, y: frame.midY))
                }
            }
        }
        return displayID(containing: currentCursorPoint())
    }

    private func backingScale(for displayID: CGDirectDisplayID) -> CGFloat {
        var scale: CGFloat = 2.0
        let work = {
            for scr in NSScreen.screens {
                if let num = scr.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber,
                   CGDirectDisplayID(num.uint32Value) == displayID {
                    scale = scr.backingScaleFactor
                    return
                }
            }
            scale = NSScreen.screens.first?.backingScaleFactor ?? 2.0
        }
        if Thread.isMainThread { work() } else { DispatchQueue.main.sync(execute: work) }
        return max(1.0, scale)
    }

    /// Exact native Quartz cursor point (top-left origin across single & multi-display setups, zero manual Y-flip).
    private func currentCursorPoint() -> CGPoint {
        if let loc = CGEvent(source: nil)?.location {
            return loc
        }
        var pt = CGPoint.zero
        let work = {
            let loc = NSEvent.mouseLocation
            let primaryH = CGDisplayBounds(CGMainDisplayID()).height
            pt = CGPoint(x: loc.x, y: primaryH - loc.y)
        }
        if Thread.isMainThread { work() } else { DispatchQueue.main.sync(execute: work) }
        return pt
    }

    private func isAccessibilityTrusted(prompt: Bool) -> Bool {
        let opts = [kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: prompt] as CFDictionary
        return AXIsProcessTrustedWithOptions(opts)
    }

    private func checkMicrophonePermission() -> (granted: Bool, state: String) {
        switch AVCaptureDevice.authorizationStatus(for: .audio) {
        case .authorized:
            return (true, "granted")
        case .notDetermined:
            return (false, "prompt")
        case .denied, .restricted:
            return (false, "denied")
        @unknown default:
            return (false, "prompt")
        }
    }

    /// Checks or prompts AppleEvents Automation permission (`com.apple.finder` is always running).
    /// Must NOT be called on the main thread when `prompt == true`.
    private func checkAutomationPermission(prompt: Bool) -> (granted: Bool, state: String) {
        let bundleID = "com.apple.finder"
        guard let data = bundleID.data(using: .utf8) else { return (false, "prompt") }
        var targetDesc = AEDesc()
        let createErr = data.withUnsafeBytes { rawBuf -> OSErr in
            guard let base = rawBuf.baseAddress else { return -50 }
            return AECreateDesc(DescType(typeApplicationBundleID), base, data.count, &targetDesc)
        }
        guard createErr == noErr else { return (false, "prompt") }
        defer { AEDisposeDesc(&targetDesc) }
        let status = AEDeterminePermissionToAutomateTarget(
            &targetDesc,
            AEEventClass(typeWildCard),
            AEEventID(typeWildCard),
            prompt
        )
        switch status {
        case noErr:
            return (true, "granted")
        case OSStatus(errAEEventWouldRequireUserConsent):
            return (false, "prompt")
        default:
            return (false, "denied")
        }
    }

    /// Checks whether Freewill has Full Disk / Bin (`~/.Trash`) & protected user folder access.
    private func checkFilesAndBinAccess() -> Bool {
        let trash = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent(".Trash")
        if (try? FileManager.default.contentsOfDirectory(atPath: trash.path)) != nil {
            return true
        }
        return false
    }

    private func currentPermissionsPayload() -> [String: Any] {
        let ax = isAccessibilityTrusted(prompt: false)
        let sr = CGPreflightScreenCaptureAccess()
        let mic = checkMicrophonePermission()
        let autoPerm = checkAutomationPermission(prompt: false)
        let files = checkFilesAndBinAccess()
        return [
            "accessibility": ax,
            "screen_recording": sr,
            "microphone": mic.granted,
            "microphone_state": mic.state,
            "automation": autoPerm.granted,
            "automation_state": autoPerm.state,
            "files_access": files
        ]
    }

    private func openPrivacyPane(_ anchor: String) {
        DispatchQueue.main.async {
            if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?\(anchor)") {
                NSWorkspace.shared.open(url)
            }
        }
    }

    private func requestMacPermission(kind: String, completion: @escaping ([String: Any]) -> Void) {
        switch kind {
        case "screen_recording":
            DispatchQueue.main.async {
                let ok = CGRequestScreenCaptureAccess()
                if !ok { self.openPrivacyPane("Privacy_ScreenCapture") }
                self.queue.async { completion(self.currentPermissionsPayload()) }
            }
        case "microphone":
            let st = AVCaptureDevice.authorizationStatus(for: .audio)
            if st == .notDetermined {
                AVCaptureDevice.requestAccess(for: .audio) { granted in
                    if !granted { self.openPrivacyPane("Privacy_Microphone") }
                    self.queue.async { completion(self.currentPermissionsPayload()) }
                }
            } else {
                if st != .authorized { openPrivacyPane("Privacy_Microphone") }
                completion(currentPermissionsPayload())
            }
        case "automation":
            DispatchQueue.global(qos: .userInitiated).async {
                let res = self.checkAutomationPermission(prompt: true)
                if !res.granted {
                    self.openPrivacyPane("Privacy_Automation")
                }
                completion(self.currentPermissionsPayload())
            }
        case "files_access":
            if !checkFilesAndBinAccess() {
                openPrivacyPane("Privacy_AllFiles")
            }
            completion(currentPermissionsPayload())
        default:
            DispatchQueue.main.async {
                let ok = self.isAccessibilityTrusted(prompt: true)
                if !ok { self.openPrivacyPane("Privacy_Accessibility") }
                self.queue.async { completion(self.currentPermissionsPayload()) }
            }
        }
    }

    private func glideCursor(to target: CGPoint, steps: Int = 6, durationUs: useconds_t = 36_000) {
        let start = currentCursorPoint()
        let stepCount = max(1, steps)
        let delay = durationUs / useconds_t(stepCount)
        for i in 1...stepCount {
            let t = Double(i) / Double(stepCount)
            let ease = t * t * (3.0 - 2.0 * t)
            let pt = CGPoint(
                x: start.x + (target.x - start.x) * ease,
                y: start.y + (target.y - start.y) * ease
            )
            CGWarpMouseCursorPosition(pt)
            let mv = CGEvent(mouseEventSource: nil, mouseType: .mouseMoved, mouseCursorPosition: pt, mouseButton: .left)
            mv?.post(tap: .cghidEventTap)
            usleep(delay)
        }
        CGAssociateMouseAndMouseCursorPosition(1)
    }

    @available(macOS 14.0, *)
    private func captureDisplayCGImage(
        targetDisplayID: CGDirectDisplayID? = nil,
        retina: Bool,
        showsCursor: Bool,
        completion: @escaping (CGImage?, CGRect, CGFloat, String?) -> Void
    ) {
        if !CGPreflightScreenCaptureAccess() {
            completion(nil, mainDisplayBounds(), 1.0, "Screen Recording permission is NOT granted for Freewill.")
            return
        }
        let wantedID = targetDisplayID ?? activeWindowDisplayID()
        SCShareableContent.getExcludingDesktopWindows(false, onScreenWindowsOnly: true) { [weak self] content, error in
            guard let self = self else { return }
            guard error == nil, let displays = content?.displays, !displays.isEmpty else {
                completion(nil, self.displayBounds(for: wantedID), 1.0, error?.localizedDescription ?? "No display found")
                return
            }
            let display = displays.first(where: { $0.displayID == wantedID })
                ?? displays.first(where: { $0.displayID == CGMainDisplayID() })
                ?? displays[0]
            let dispBounds = self.displayBounds(for: display.displayID)
            let scale: CGFloat = retina ? self.backingScale(for: display.displayID) : 1.0

            let filter = SCContentFilter(display: display, excludingWindows: [])
            let config = SCStreamConfiguration()
            // Lock sourceRect to exact display logical bounds & scalesToFit = false so pixel mapping is 1:1
            // with ZERO letterboxing, aspect distortion, or notch/menu-bar Y drift on any Mac or external monitor.
            config.sourceRect = CGRect(origin: .zero, size: dispBounds.size)
            config.width = max(1, Int((dispBounds.width * scale).rounded()))
            config.height = max(1, Int((dispBounds.height * scale).rounded()))
            config.scalesToFit = false
            config.showsCursor = showsCursor

            SCScreenshotManager.captureImage(contentFilter: filter, configuration: config) { cgImage, capErr in
                guard capErr == nil, let img = cgImage else {
                    completion(nil, dispBounds, scale, capErr?.localizedDescription ?? "capture failed")
                    return
                }
                completion(img, dispBounds, scale, nil)
            }
        }
    }

    private func captureScreenshotPNG(completion: @escaping (Data?) -> Void) {
        if #available(macOS 14.0, *) {
            captureDisplayCGImage(targetDisplayID: nil, retina: false, showsCursor: true) { cgImage, _, _, _ in
                guard let img = cgImage else {
                    completion(nil)
                    return
                }
                let rep = NSBitmapImageRep(cgImage: img)
                completion(rep.representation(using: .png, properties: [:]))
            }
        } else {
            completion(nil)
        }
    }

    private func liveAXFrame(_ elem: AXUIElement) -> CGRect? {
        var posRef: CFTypeRef?
        var szRef: CFTypeRef?
        guard AXUIElementCopyAttributeValue(elem, kAXPositionAttribute as CFString, &posRef) == .success,
              AXUIElementCopyAttributeValue(elem, kAXSizeAttribute as CFString, &szRef) == .success,
              let pr = posRef, let sr = szRef else {
            return nil
        }
        var p = CGPoint.zero
        var s = CGSize.zero
        guard AXValueGetValue(pr as! AXValue, .cgPoint, &p),
              AXValueGetValue(sr as! AXValue, .cgSize, &s),
              s.width >= 4, s.height >= 4 else {
            return nil
        }
        return CGRect(origin: p, size: s)
    }

    private func axStringAttr(_ elem: AXUIElement, _ attr: String) -> String? {
        var val: CFTypeRef?
        if AXUIElementCopyAttributeValue(elem, attr as CFString, &val) == .success, let s = val as? String {
            let t = s.trimmingCharacters(in: .whitespacesAndNewlines)
            return t.isEmpty ? nil : t
        }
        return nil
    }

    /// Walks macOS Accessibility (`AXUIElement`) for the frontmost app's menu bar + focused window
    /// (bounded to <= 65ms) to collect exact 0.0px ground-truth bounds for interactive UI controls.
    private func collectAXElements(displayBounds: CGRect, maxCount: Int = 85) -> [ScreenElement] {
        guard isAccessibilityTrusted(prompt: false) else { return [] }
        var frontPid: pid_t = 0
        DispatchQueue.main.sync {
            frontPid = NSWorkspace.shared.frontmostApplication?.processIdentifier ?? 0
        }
        guard frontPid > 0 else { return [] }

        let axApp = AXUIElementCreateApplication(frontPid)
        // Enable Chromium/Electron/WebKit accessibility tree if the app exposes it lazily.
        AXUIElementSetAttributeValue(axApp, "AXManualAccessibility" as CFString, kCFBooleanTrue)
        AXUIElementSetAttributeValue(axApp, "AXEnhancedUserInterface" as CFString, kCFBooleanTrue)

        let interactiveRoles: Set<String> = [
            "AXButton", "AXLink", "AXTextField", "AXTextArea", "AXSearchField",
            "AXCheckBox", "AXRadioButton", "AXPopUpButton", "AXMenuButton",
            "AXMenuBarItem", "AXMenuItem", "AXTab", "AXSlider", "AXIncrementor",
            "AXDisclosureTriangle", "AXComboBox", "AXColorWell", "AXSegmentedControl"
        ]
        let inputRoles: Set<String> = ["AXTextField", "AXTextArea", "AXSearchField", "AXComboBox"]

        let deadline = CFAbsoluteTimeGetCurrent() + 0.120
        var visited = 0
        let maxVisited = 950
        var out: [ScreenElement] = []

        func recordElement(_ el: AXUIElement, role: String) {
            guard let rect = liveAXFrame(el) else { return }
            let clipped = rect.intersection(displayBounds)
            let reasonableSize = clipped.width >= 6 && clipped.height >= 6
                && clipped.width < displayBounds.width * 0.92
                && clipped.height < displayBounds.height * 0.85
            guard reasonableSize && (interactiveRoles.contains(role) || role == "AXImage") else { return }
            let title = axStringAttr(el, kAXTitleAttribute as String)
            let desc = axStringAttr(el, kAXDescriptionAttribute as String)
            let placeholder = axStringAttr(el, "AXPlaceholderValue")
            let help = axStringAttr(el, kAXHelpAttribute as String)
            let valStr = inputRoles.contains(role) ? axStringAttr(el, kAXValueAttribute as String) : nil
            let rawLabel = title ?? desc ?? placeholder ?? help ?? valStr ?? ""
            let cleanLabel = rawLabel.replacingOccurrences(of: "\n", with: " ").prefix(60)
            let shouldKeep = !cleanLabel.isEmpty || inputRoles.contains(role) || role == "AXSlider"
            guard shouldKeep else { return }
            let dup = out.contains { existing in
                abs(existing.frame.midX - clipped.midX) < 6 &&
                abs(existing.frame.midY - clipped.midY) < 6 &&
                existing.label.caseInsensitiveCompare(String(cleanLabel)) == .orderedSame
            }
            if !dup {
                let shortRole = role.hasPrefix("AX") ? String(role.dropFirst(2)) : role
                let id = "E\(out.count + 1)"
                out.append(ScreenElement(
                    id: id,
                    source: "ax",
                    role: shortRole,
                    label: String(cleanLabel),
                    frame: clipped,
                    axElement: el
                ))
            }
        }

        func walk(_ el: AXUIElement, depth: Int) {
            if depth > 13 || out.count >= maxCount || visited >= maxVisited || CFAbsoluteTimeGetCurrent() > deadline {
                return
            }
            visited += 1
            let role = axStringAttr(el, kAXRoleAttribute as String) ?? ""
            // Never descend into hidden dropdown AXMenu subtrees inside menu bars.
            if role == "AXMenu" && depth > 0 { return }
            recordElement(el, role: role)
            var kidsRef: CFTypeRef?
            if AXUIElementCopyAttributeValue(el, kAXChildrenAttribute as CFString, &kidsRef) == .success,
               let kids = kidsRef as? [AXUIElement] {
                for k in kids.prefix(80) {
                    walk(k, depth: depth + 1)
                    if out.count >= maxCount || visited >= maxVisited || CFAbsoluteTimeGetCurrent() > deadline { break }
                }
            }
        }

        // 1. Walk the active focused window FIRST so toolbar buttons, tabs, inputs, and links always get E* IDs!
        var winRef: CFTypeRef?
        if AXUIElementCopyAttributeValue(axApp, kAXFocusedWindowAttribute as CFString, &winRef) == .success, let win = winRef {
            walk(win as! AXUIElement, depth: 0)
        }
        // 2. Collect top-level menu bar items (1 level only — never descend into closed dropdown menus).
        var mbRef: CFTypeRef?
        if AXUIElementCopyAttributeValue(axApp, kAXMenuBarAttribute as CFString, &mbRef) == .success,
           let mb = mbRef {
            var kidsRef: CFTypeRef?
            if AXUIElementCopyAttributeValue(mb as! AXUIElement, kAXChildrenAttribute as CFString, &kidsRef) == .success,
               let items = kidsRef as? [AXUIElement] {
                for item in items.prefix(16) {
                    if out.count >= maxCount { break }
                    let r = axStringAttr(item, kAXRoleAttribute as String) ?? "AXMenuBarItem"
                    recordElement(item, role: r)
                }
            }
        }
        return out
    }

    private func captureAndInspectScreen(query: String?, completion: @escaping (Bool, String) -> Void) {
        if !CGPreflightScreenCaptureAccess() {
            DispatchQueue.main.async { _ = CGRequestScreenCaptureAccess() }
            completion(false, "Error: macOS Screen Recording permission is NOT granted for Freewill. Enable Freewill in System Settings -> Privacy & Security -> Screen Recording (or Settings -> Permissions), then restart Freewill if macOS asks.")
            return
        }

        if #available(macOS 14.0, *) {
            // Capture the display owning the frontmost window at native Retina backing resolution
            // so multi-monitor Macs (Retina + 1x external) map 1:1 to global Quartz coordinates.
            captureDisplayCGImage(targetDisplayID: nil, retina: true, showsCursor: false) { [weak self] cgImage, dispBounds, scale, errMsg in
                guard let self = self else { return }
                guard let img = cgImage else {
                    completion(false, "Error: live screen capture unavailable (\(errMsg ?? "capture failed")). Check Screen Recording permission for Freewill.")
                    return
                }
                self.buildPrecisionScreenMap(on: img, displayBounds: dispBounds, scale: scale, query: query, completion: completion)
            }
        } else {
            completion(false, "Error: macOS 14+ required for ScreenCaptureKit live vision.")
        }
    }

    private func visionBoxToQuartzRect(_ box: CGRect, displayBounds: CGRect) -> CGRect {
        // Vision normalized coordinates: origin at BOTTOM-LEFT (0..1).
        // Quartz / CGEvent / AX coordinates: origin at TOP-LEFT of displayBounds.
        let x = displayBounds.origin.x + box.origin.x * displayBounds.width
        let y = displayBounds.origin.y + (1.0 - (box.origin.y + box.size.height)) * displayBounds.height
        let w = max(2.0, box.size.width * displayBounds.width)
        let h = max(2.0, box.size.height * displayBounds.height)
        return CGRect(x: x, y: y, width: w, height: h)
    }

    private func buildPrecisionScreenMap(
        on cgImage: CGImage,
        displayBounds: CGRect,
        scale: CGFloat,
        query: String?,
        completion: @escaping (Bool, String) -> Void
    ) {
        let cur = currentCursorPoint()
        let axOk = isAccessibilityTrusted(prompt: false)
        var frontApp = "Unknown"
        DispatchQueue.main.sync {
            frontApp = NSWorkspace.shared.frontmostApplication?.localizedName ?? "Unknown"
        }

        // 1. Ground-truth macOS Accessibility interactive UI elements (0.0px error).
        let axElements = collectAXElements(displayBounds: displayBounds, maxCount: 85)

        // 2. Native Retina `.accurate` Vision OCR with word-level boundingBox splitting on wide horizontal bars.
        let req = VNRecognizeTextRequest()
        req.recognitionLevel = .accurate
        req.usesLanguageCorrection = true

        var ocrElements: [ScreenElement] = []
        let handler = VNImageRequestHandler(cgImage: cgImage, options: [:])
        do {
            try handler.perform([req])
            if let results = req.results {
                for obs in results {
                    guard let top = obs.topCandidates(1).first else { continue }
                    let rawText = top.string.trimmingCharacters(in: .whitespacesAndNewlines)
                    if rawText.isEmpty { continue }
                    let fullRect = visionBoxToQuartzRect(obs.boundingBox, displayBounds: displayBounds)

                    // Split wide top-bar rows (menu bars / toolbars / tab strips) into individual word boxes
                    // using Vision's exact sub-range `boundingBox(for:)`, while keeping normal prose sentences intact.
                    var pieces: [(String, CGRect)] = []
                    if fullRect.origin.y < 105 && fullRect.width > 180 && rawText.contains(" ") {
                        let ns = rawText as NSString
                        var searchStart = 0
                        while searchStart < ns.length {
                            while searchStart < ns.length && CharacterSet.whitespaces.contains(UnicodeScalar(ns.character(at: searchStart))!) {
                                searchStart += 1
                            }
                            if searchStart >= ns.length { break }
                            var end = searchStart
                            while end < ns.length && !CharacterSet.whitespaces.contains(UnicodeScalar(ns.character(at: end))!) {
                                end += 1
                            }
                            let wordRange = NSRange(location: searchStart, length: end - searchStart)
                            if let swiftRange = Range(wordRange, in: rawText),
                               let subObs = try? top.boundingBox(for: swiftRange) {
                                let subRect = visionBoxToQuartzRect(subObs.boundingBox, displayBounds: displayBounds)
                                let word = String(rawText[swiftRange])
                                if word.count >= 2 || subRect.width >= 10 {
                                    pieces.append((word, subRect))
                                }
                            }
                            searchStart = end
                        }
                    }
                    if pieces.isEmpty {
                        pieces.append((rawText, fullRect))
                    }

                    for (label, rect) in pieces {
                        // Skip OCR items already represented by a ground-truth AX element at the same spot.
                        let coveredByAX = axElements.contains { ax in
                            let nearCenter = abs(ax.frame.midX - rect.midX) < 16 && abs(ax.frame.midY - rect.midY) < 14
                            let containsMid = ax.frame.insetBy(dx: -4, dy: -4).contains(CGPoint(x: rect.midX, y: rect.midY))
                            let sameText = !ax.label.isEmpty && (
                                ax.label.localizedCaseInsensitiveContains(label) ||
                                label.localizedCaseInsensitiveContains(ax.label)
                            )
                            return (nearCenter && sameText) || (containsMid && sameText)
                        }
                        if coveredByAX { continue }
                        let id = "T\(ocrElements.count + 1)"
                        ocrElements.append(ScreenElement(
                            id: id,
                            source: "ocr",
                            role: "Text",
                            label: String(label.prefix(70)),
                            frame: rect,
                            axElement: nil
                        ))
                        if ocrElements.count >= 110 { break }
                    }
                    if ocrElements.count >= 110 { break }
                }
            }
        } catch {
            if axElements.isEmpty {
                completion(false, "Vision OCR error: \(error)")
                return
            }
        }

        // Persist full snapshot for instant pixel-exact `element_id` lookup in `/act` and `/screen-preview`.
        var map: [String: ScreenElement] = [:]
        for el in axElements { map[el.id] = el }
        for el in ocrElements { map[el.id] = el }
        elementsLock.lock()
        lastElements = map
        lastDisplayBounds = displayBounds
        elementsLock.unlock()

        let q = (query ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        let filterFn: (ScreenElement) -> Bool = { el in
            if q.isEmpty { return true }
            return el.label.localizedCaseInsensitiveContains(q) || el.role.localizedCaseInsensitiveContains(q) || el.id.caseInsensitiveCompare(q) == .orderedSame
        }

        let shownAX = axElements.filter(filterFn)
        let shownOCR = ocrElements.filter(filterFn)

        var lines: [String] = []
        lines.append("Frontmost App: \(frontApp) | Screen: \(Int(displayBounds.width))x\(Int(displayBounds.height)) (Retina \(Int(scale))x) | Cursor: (\(Int(cur.x.rounded())), \(Int(cur.y.rounded()))) | Accessibility: \(axOk ? "Granted" : "Not granted")")
        lines.append("Targeting: pass `element_id` (e.g. `E1` or `T1`) to `mac_screen_act` or `mac_screen_see(action=\"preview\")` for pixel-exact 0px targeting, or use exact logical (x, y) coordinates.")
        if !q.isEmpty {
            lines.append("Filter: \"\(q)\" (\(shownAX.count) AX + \(shownOCR.count) OCR matches)")
        }
        if !shownAX.isEmpty {
            lines.append("-- Interactive UI Elements (AX ground truth) --")
            for el in shownAX.prefix(75) {
                let cx = Int(el.frame.midX.rounded())
                let cy = Int(el.frame.midY.rounded())
                lines.append("\(el.id) [\(el.role)] \"\(el.label)\" @(\(cx), \(cy)) [\(Int(el.frame.origin.x.rounded())),\(Int(el.frame.origin.y.rounded())) \(Int(el.frame.width.rounded()))x\(Int(el.frame.height.rounded()))]")
            }
        }
        if !shownOCR.isEmpty {
            lines.append("-- Visible Screen Text (Retina OCR) --")
            for el in shownOCR.prefix(90) {
                let cx = Int(el.frame.midX.rounded())
                let cy = Int(el.frame.midY.rounded())
                lines.append("\(el.id) \"\(el.label)\" @(\(cx), \(cy)) [\(Int(el.frame.origin.x.rounded())),\(Int(el.frame.origin.y.rounded())) \(Int(el.frame.width.rounded()))x\(Int(el.frame.height.rounded()))]")
            }
        }
        if shownAX.isEmpty && shownOCR.isEmpty {
            lines.append(q.isEmpty ? "No visible elements detected." : "No visible elements matched \"\(q)\".")
        }
        completion(true, lines.joined(separator: "\n"))
    }

    /// Resolves an `element_id` (e.g. "E4" or "T12") to its live ground-truth Quartz frame & click centre.
    /// For AX elements, re-reads live `AXPosition`/`AXSize` right before acting to eliminate any drift!
    private func resolveElement(id: String) -> (frame: CGRect, label: String, role: String)? {
        let key = id.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        elementsLock.lock()
        let found = lastElements[key]
        elementsLock.unlock()
        guard let el = found else { return nil }
        if let ax = el.axElement, let fresh = liveAXFrame(ax) {
            return (fresh, el.label, el.role)
        }
        return (el.frame, el.label, el.role)
    }

    /// Captures a calibrated Retina PNG crop around an `element_id` or logical `(x, y, width, height)` box,
    /// drawing a crisp target box + exact click crosshair in top-left Quartz -> Retina pixel space (0px drift).
    private func captureElementPreview(_ obj: [String: Any], completion: @escaping (Bool, String) -> Void) {
        if #available(macOS 14.0, *) {
            let elemId = (obj["element_id"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            let padding = max(24.0, min(320.0, (obj["padding"] as? NSNumber)?.doubleValue ?? 110.0))

            var targetFrame: CGRect
            var label = ""
            var role = "Region"
            var resolvedId = ""

            if !elemId.isEmpty {
                guard let resolved = resolveElement(id: elemId) else {
                    completion(false, jsonEncode(["ok": false, "error": "Unknown element_id `\(elemId)`. Call mac_screen_see first to refresh element IDs."]))
                    return
                }
                targetFrame = resolved.frame
                label = resolved.label
                role = resolved.role
                resolvedId = elemId.uppercased()
            } else if let xNum = obj["x"] as? NSNumber, let yNum = obj["y"] as? NSNumber {
                let cx = xNum.doubleValue
                let cy = yNum.doubleValue
                let w = max(12.0, (obj["width"] as? NSNumber)?.doubleValue ?? 96.0)
                let h = max(12.0, (obj["height"] as? NSNumber)?.doubleValue ?? 44.0)
                targetFrame = CGRect(x: cx - w * 0.5, y: cy - h * 0.5, width: w, height: h)
                label = "(\(Int(cx.rounded())), \(Int(cy.rounded())))"
            } else {
                completion(false, jsonEncode(["ok": false, "error": "Provide either `element_id` or `(x, y)` for preview."]))
                return
            }

            let targetDisp = displayID(containing: CGPoint(x: targetFrame.midX, y: targetFrame.midY))
            captureDisplayCGImage(targetDisplayID: targetDisp, retina: true, showsCursor: false) { [weak self] cgImage, dispBounds, scale, errMsg in
                guard let self = self else { return }
                guard let img = cgImage else {
                    completion(false, self.jsonEncode(["ok": false, "error": errMsg ?? "Screen capture failed"]))
                    return
                }
                let imgW = CGFloat(img.width)
                let imgH = CGFloat(img.height)
                let scaleX = imgW / max(1.0, dispBounds.width)
                let scaleY = imgH / max(1.0, dispBounds.height)

                // Logical crop box clamped to display bounds
                let cropLogical = targetFrame.insetBy(dx: -padding, dy: -padding).intersection(dispBounds)
                guard cropLogical.width >= 8 && cropLogical.height >= 8 else {
                    completion(false, self.jsonEncode(["ok": false, "error": "Target is outside the visible display bounds."]))
                    return
                }

                // `CGImage.cropping(to:)` uses TOP-LEFT pixel origin (exact match to Quartz top-left * scale).
                let pxX = floor((cropLogical.origin.x - dispBounds.origin.x) * scaleX)
                let pxY = floor((cropLogical.origin.y - dispBounds.origin.y) * scaleY)
                let pxW = min(imgW - pxX, ceil(cropLogical.width * scaleX))
                let pxH = min(imgH - pxY, ceil(cropLogical.height * scaleY))
                let cropPxRect = CGRect(x: pxX, y: pxY, width: max(1, pxW), height: max(1, pxH))

                guard let cropped = img.cropping(to: cropPxRect) else {
                    completion(false, self.jsonEncode(["ok": false, "error": "Failed cropping screenshot region."]))
                    return
                }

                let cw = cropped.width
                let ch = cropped.height
                guard let ctx = CGContext(
                    data: nil,
                    width: cw,
                    height: ch,
                    bitsPerComponent: 8,
                    bytesPerRow: cw * 4,
                    space: CGColorSpaceCreateDeviceRGB(),
                    bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
                ) else {
                    completion(false, self.jsonEncode(["ok": false, "error": "Failed creating preview graphics context."]))
                    return
                }

                // Draw cropped Retina image cleanly (CGContext origin is BOTTOM-LEFT).
                ctx.draw(cropped, in: CGRect(x: 0, y: 0, width: cw, height: ch))

                // Convert target element bounds & exact click centre into CGContext bottom-left coordinates.
                let elLeftPx = (targetFrame.origin.x - dispBounds.origin.x) * scaleX - pxX
                let elTopPx = (targetFrame.origin.y - dispBounds.origin.y) * scaleY - pxY
                let elWPx = targetFrame.width * scaleX
                let elHPx = targetFrame.height * scaleY
                let elCtxY = CGFloat(ch) - (elTopPx + elHPx)

                // Crisp cyan target bounding box
                ctx.setStrokeColor(CGColor(red: 0.15, green: 0.85, blue: 0.95, alpha: 0.95))
                ctx.setLineWidth(max(2.0, scaleX * 1.5))
                ctx.stroke(CGRect(x: elLeftPx, y: elCtxY, width: elWPx, height: elHPx))

                // Crisp red exact click crosshair + dot at true centre (midX, midY)
                let midXPx = (targetFrame.midX - dispBounds.origin.x) * scaleX - pxX
                let midTopPx = (targetFrame.midY - dispBounds.origin.y) * scaleY - pxY
                let midCtxY = CGFloat(ch) - midTopPx
                let arm = max(10.0, scaleX * 8.0)

                ctx.setStrokeColor(CGColor(red: 1.0, green: 0.22, blue: 0.22, alpha: 0.98))
                ctx.setLineWidth(max(2.0, scaleX * 1.25))
                ctx.move(to: CGPoint(x: midXPx - arm, y: midCtxY))
                ctx.addLine(to: CGPoint(x: midXPx + arm, y: midCtxY))
                ctx.move(to: CGPoint(x: midXPx, y: midCtxY - arm))
                ctx.addLine(to: CGPoint(x: midXPx, y: midCtxY + arm))
                ctx.strokePath()

                let r = max(3.5, scaleX * 2.5)
                ctx.setFillColor(CGColor(red: 1.0, green: 0.22, blue: 0.22, alpha: 1.0))
                ctx.fillEllipse(in: CGRect(x: midXPx - r, y: midCtxY - r, width: r * 2, height: r * 2))

                guard let annotated = ctx.makeImage() else {
                    completion(false, self.jsonEncode(["ok": false, "error": "Failed finalizing preview image."]))
                    return
                }

                let rep = NSBitmapImageRep(cgImage: annotated)
                guard let png = rep.representation(using: .png, properties: [:]) else {
                    completion(false, self.jsonEncode(["ok": false, "error": "Failed encoding PNG preview."]))
                    return
                }

                let runtimeDir = FileManager.default.homeDirectoryForCurrentUser
                    .appendingPathComponent(".freewill/runtime")
                try? FileManager.default.createDirectory(at: runtimeDir, withIntermediateDirectories: true)
                let outPath = runtimeDir.appendingPathComponent("screen_preview.png")
                do {
                    try png.write(to: outPath)
                } catch {
                    completion(false, self.jsonEncode(["ok": false, "error": "Failed writing preview: \(error)"]))
                    return
                }

                let ts = Int(Date().timeIntervalSince1970 * 1000)
                completion(true, self.jsonEncode([
                    "ok": true,
                    "path": outPath.path,
                    "url": "/api/screen/preview?t=\(ts)",
                    "element_id": resolvedId,
                    "role": role,
                    "label": label,
                    "center": [Int(targetFrame.midX.rounded()), Int(targetFrame.midY.rounded())],
                    "bounds": [
                        Int(targetFrame.origin.x.rounded()),
                        Int(targetFrame.origin.y.rounded()),
                        Int(targetFrame.width.rounded()),
                        Int(targetFrame.height.rounded())
                    ],
                    "screen": [Int(dispBounds.width), Int(dispBounds.height)],
                    "scale": Double(scale)
                ]))
            }
        } else {
            completion(false, jsonEncode(["ok": false, "error": "macOS 14+ required for ScreenCaptureKit preview."]))
        }
    }

    private func executeAction(_ obj: [String: Any]) -> (Bool, String) {
        let action = (obj["action"] as? String) ?? ""
        if action == "open_url" {
            let urlStr = (obj["text"] as? String) ?? ""
            guard let u = URL(string: urlStr) else { return (false, "Invalid URL: \(urlStr)") }
            let ok = NSWorkspace.shared.open(u)
            return ok ? (true, "Opened \(urlStr)") : (false, "Failed opening \(urlStr)")
        }

        guard isAccessibilityTrusted(prompt: false) else {
            DispatchQueue.main.async { _ = self.isAccessibilityTrusted(prompt: true) }
            return (false, "Error: macOS Accessibility permission is NOT granted for Freewill. Enable Freewill in System Settings -> Privacy & Security -> Accessibility (or Settings -> Permissions), then retry.")
        }

        var x = (obj["x"] as? NSNumber)?.doubleValue ?? 0
        var y = (obj["y"] as? NSNumber)?.doubleValue ?? 0
        var x2 = (obj["x2"] as? NSNumber)?.doubleValue ?? x
        var y2 = (obj["y2"] as? NSNumber)?.doubleValue ?? y
        let dx = (obj["dx"] as? NSNumber)?.int32Value ?? 0
        let dy = (obj["dy"] as? NSNumber)?.int32Value ?? -320
        let dwellMs = (obj["dwell_ms"] as? NSNumber)?.intValue ?? 200
        let text = (obj["text"] as? String) ?? ""
        var resolvedTag = ""

        if let elemId = (obj["element_id"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines), !elemId.isEmpty {
            guard let res = resolveElement(id: elemId) else {
                return (false, "Error: unknown element_id `\(elemId)`. Call `mac_screen_see` first to get live element IDs.")
            }
            x = Double(res.frame.midX)
            y = Double(res.frame.midY)
            resolvedTag = " \(elemId.uppercased()) [\(res.role)] \"\(res.label)\""
            if obj["x2"] == nil && obj["y2"] == nil {
                x2 = x
                y2 = y
            }
        }
        if let targetId = (obj["target_element_id"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines), !targetId.isEmpty {
            guard let res2 = resolveElement(id: targetId) else {
                return (false, "Error: unknown target_element_id `\(targetId)`. Call `mac_screen_see` first to get live element IDs.")
            }
            x2 = Double(res2.frame.midX)
            y2 = Double(res2.frame.midY)
        }

        switch action {
        case "move", "hover":
            glideCursor(to: CGPoint(x: x, y: y), steps: 8, durationUs: 55_000)
            if dwellMs > 0 { usleep(useconds_t(min(dwellMs, 2000) * 1000)) }
            return (true, "Moved cursor to\(resolvedTag) (\(Int(x.rounded())), \(Int(y.rounded())))")

        case "click", "double_click", "right_click":
            let doubleClick = action == "double_click"
            let rightClick = action == "right_click"
            let pt = CGPoint(x: x, y: y)
            glideCursor(to: pt, steps: 6, durationUs: 36_000)
            usleep(14_000)
            let downType: CGEventType = rightClick ? .rightMouseDown : .leftMouseDown
            let upType: CGEventType = rightClick ? .rightMouseUp : .leftMouseUp
            let button: CGMouseButton = rightClick ? .right : .left
            let clicks = doubleClick ? 2 : 1
            for i in 1...clicks {
                let down = CGEvent(mouseEventSource: nil, mouseType: downType, mouseCursorPosition: pt, mouseButton: button)
                down?.setIntegerValueField(.mouseEventClickState, value: Int64(i))
                down?.post(tap: .cghidEventTap)
                usleep(24_000)
                let up = CGEvent(mouseEventSource: nil, mouseType: upType, mouseCursorPosition: pt, mouseButton: button)
                up?.setIntegerValueField(.mouseEventClickState, value: Int64(i))
                up?.post(tap: .cghidEventTap)
                usleep(30_000)
            }
            let kind = rightClick ? "Right-clicked" : (doubleClick ? "Double-clicked" : "Clicked")
            return (true, "\(kind)\(resolvedTag) at (\(Int(x.rounded())), \(Int(y.rounded())))")

        case "drag":
            let start = CGPoint(x: x, y: y)
            let end = CGPoint(x: x2, y: y2)
            glideCursor(to: start, steps: 10, durationUs: 70_000)
            usleep(30_000)
            let down = CGEvent(mouseEventSource: nil, mouseType: .leftMouseDown, mouseCursorPosition: start, mouseButton: .left)
            down?.post(tap: .cghidEventTap)
            usleep(40_000)
            let steps = 18
            for i in 1...steps {
                let t = Double(i) / Double(steps)
                let ease = t * t * (3.0 - 2.0 * t)
                let pt = CGPoint(x: start.x + (end.x - start.x) * ease, y: start.y + (end.y - start.y) * ease)
                CGWarpMouseCursorPosition(pt)
                let drag = CGEvent(mouseEventSource: nil, mouseType: .leftMouseDragged, mouseCursorPosition: pt, mouseButton: .left)
                drag?.post(tap: .cghidEventTap)
                usleep(12_000)
            }
            let up = CGEvent(mouseEventSource: nil, mouseType: .leftMouseUp, mouseCursorPosition: end, mouseButton: .left)
            up?.post(tap: .cghidEventTap)
            return (true, "Dragged from (\(Int(x)), \(Int(y))) to (\(Int(x2)), \(Int(y2)))")

        case "scroll":
            if obj["x"] != nil && obj["y"] != nil {
                glideCursor(to: CGPoint(x: x, y: y), steps: 8, durationUs: 50_000)
                usleep(20_000)
            }
            let steps: Int32 = 5
            let stepY = dy / steps
            let remY = dy % steps
            let stepX = dx / steps
            let remX = dx % steps
            for i in 0..<steps {
                let curY = stepY + (i == 0 ? remY : 0)
                let curX = stepX + (i == 0 ? remX : 0)
                if let ev = CGEvent(scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 2, wheel1: curY, wheel2: curX, wheel3: 0) {
                    ev.post(tap: .cghidEventTap)
                }
                usleep(18_000)
            }
            return (true, "Scrolled (dx=\(dx), dy=\(dy))")

        case "type":
            let src = CGEventSource(stateID: .hidSystemState)
            for scalar in text.utf16 {
                var ch = scalar
                let down = CGEvent(keyboardEventSource: src, virtualKey: 0, keyDown: true)
                down?.keyboardSetUnicodeString(stringLength: 1, unicodeString: &ch)
                down?.post(tap: .cghidEventTap)
                let up = CGEvent(keyboardEventSource: src, virtualKey: 0, keyDown: false)
                up?.keyboardSetUnicodeString(stringLength: 1, unicodeString: &ch)
                up?.post(tap: .cghidEventTap)
                usleep(8_000)
            }
            return (true, "Typed \(text.count) characters")

        case "hotkey":
            let lower = text.lowercased().trimmingCharacters(in: .whitespacesAndNewlines)
            var flags: CGEventFlags = []
            let parts = lower.split(separator: "+").map { String($0).trimmingCharacters(in: .whitespaces) }
            for part in parts.dropLast() {
                switch part {
                case "cmd", "command", "meta": flags.insert(.maskCommand)
                case "shift": flags.insert(.maskShift)
                case "opt", "option", "alt": flags.insert(.maskAlternate)
                case "ctrl", "control": flags.insert(.maskControl)
                default: break
                }
            }
            let keyPart = parts.last ?? lower
            let keyMap: [String: CGKeyCode] = [
                "a": 0, "s": 1, "d": 2, "f": 3, "h": 4, "g": 5, "z": 6, "x": 7, "c": 8, "v": 9,
                "b": 11, "q": 12, "w": 13, "e": 14, "r": 15, "y": 16, "t": 17, "1": 18, "2": 19,
                "3": 20, "4": 21, "6": 22, "5": 23, "=": 24, "9": 25, "7": 26, "-": 27, "8": 28,
                "0": 29, "]": 30, "o": 31, "u": 32, "[": 33, "i": 34, "p": 35, "return": 36,
                "enter": 36, "l": 37, "j": 38, "'": 39, "k": 40, ";": 41, "\\": 42, ",": 43,
                "/": 44, "n": 45, "m": 46, ".": 47, "tab": 48, "space": 49, "`": 50,
                "backspace": 51, "delete": 51, "escape": 53, "esc": 53,
                "f1": 122, "f2": 120, "f3": 99, "f4": 118, "f5": 96, "f6": 97,
                "f7": 98, "f8": 100, "f9": 101, "f10": 109, "f11": 103, "f12": 111,
                "home": 115, "pageup": 116, "forwarddelete": 117, "end": 119, "pagedown": 121,
                "left": 123, "right": 124, "down": 125, "up": 126
            ]
            guard let code = keyMap[keyPart] else {
                return (false, "Unsupported key `\(keyPart)`")
            }
            let down = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: true)
            down?.flags = flags
            down?.post(tap: .cghidEventTap)
            usleep(18_000)
            let up = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: false)
            up?.flags = flags
            up?.post(tap: .cghidEventTap)
            return (true, "Sent key `\(text)`")

        default:
            return (false, "Unknown action `\(action)`")
        }
    }

    private func sendCmdShortcut(_ keyCode: CGKeyCode, shift: Bool = false) {
        var flags: CGEventFlags = [.maskCommand]
        if shift { flags.insert(.maskShift) }
        let down = CGEvent(keyboardEventSource: nil, virtualKey: keyCode, keyDown: true)
        down?.flags = flags
        down?.post(tap: .cghidEventTap)
        usleep(16_000)
        let up = CGEvent(keyboardEventSource: nil, virtualKey: keyCode, keyDown: false)
        up?.flags = flags
        up?.post(tap: .cghidEventTap)
    }

    private func pastePreservingClipboard(_ text: String) {
        var saved: String? = nil
        DispatchQueue.main.sync {
            let pb = NSPasteboard.general
            saved = pb.string(forType: .string)
            pb.clearContents()
            pb.setString(text, forType: .string)
        }
        usleep(18_000)
        sendCmdShortcut(9) // Cmd+V
        usleep(115_000)
        DispatchQueue.main.sync {
            let pb = NSPasteboard.general
            pb.clearContents()
            if let prev = saved {
                pb.setString(prev, forType: .string)
            }
        }
    }

    private func inspectFocusedAXField() -> (appName: String, bundleId: String, role: String, placeholder: String, value: String?, selected: String?, hasCaret: Bool) {
        var appName = "Unknown"
        var bundleId = ""
        DispatchQueue.main.sync {
            if let app = NSWorkspace.shared.frontmostApplication {
                appName = app.localizedName ?? "Unknown"
                bundleId = app.bundleIdentifier ?? ""
            }
        }
        let sysWide = AXUIElementCreateSystemWide()
        var focusedRef: CFTypeRef?
        let err = AXUIElementCopyAttributeValue(sysWide, kAXFocusedUIElementAttribute as CFString, &focusedRef)
        guard err == .success, let elemRef = focusedRef else {
            return (appName, bundleId, "none", "", nil, nil, false)
        }
        let elem = elemRef as! AXUIElement

        func strAttr(_ attr: String) -> String? {
            var val: CFTypeRef?
            if AXUIElementCopyAttributeValue(elem, attr as CFString, &val) == .success, let s = val as? String {
                return s
            }
            return nil
        }

        var rangeVal: CFTypeRef?
        let hasCaret = AXUIElementCopyAttributeValue(elem, kAXSelectedTextRangeAttribute as CFString, &rangeVal) == .success
        let role = strAttr(kAXRoleAttribute as String) ?? "unknown"
        let placeholder = strAttr("AXPlaceholderValue") ?? strAttr(kAXDescriptionAttribute as String) ?? ""
        let value = strAttr(kAXValueAttribute as String)
        let selected = strAttr(kAXSelectedTextAttribute as String)
        return (appName, bundleId, role, placeholder, value, selected, hasCaret)
    }

    private func readFieldViaClipboardFallback() -> String {
        var saved: String? = nil
        DispatchQueue.main.sync {
            let pb = NSPasteboard.general
            saved = pb.string(forType: .string)
            pb.clearContents()
        }
        sendCmdShortcut(0) // Cmd+A
        usleep(35_000)
        sendCmdShortcut(8) // Cmd+C
        usleep(85_000)
        var copied = ""
        DispatchQueue.main.sync {
            let pb = NSPasteboard.general
            copied = pb.string(forType: .string) ?? ""
            pb.clearContents()
            if let prev = saved {
                pb.setString(prev, forType: .string)
            }
        }
        return copied
    }

    private func jsonEncode(_ dict: [String: Any]) -> String {
        guard let data = try? JSONSerialization.data(withJSONObject: dict, options: []),
              let str = String(data: data, encoding: .utf8) else {
            return "{\"ok\":false}"
        }
        return str
    }

    /// Wispr-Flow-style focused input inspection, instant clipboard-preserved dictation insertion,
    /// and surgical in-field text editing (start, middle, end, selection, or full rewrite).
    private func executeDictate(_ obj: [String: Any]) -> (Bool, String) {
        guard isAccessibilityTrusted(prompt: false) else {
            DispatchQueue.main.async { _ = self.isAccessibilityTrusted(prompt: true) }
            return (false, jsonEncode([
                "ok": false,
                "error": "macOS Accessibility permission is required for live dictation and input field editing. Enable Freewill in System Settings -> Privacy & Security -> Accessibility."
            ]))
        }

        let action = (obj["action"] as? String) ?? "inspect_field"
        let text = (obj["text"] as? String) ?? ""
        let target = (obj["target"] as? String) ?? ""
        let replacement = (obj["replacement"] as? String) ?? ""

        let info = inspectFocusedAXField()
        let isEditableRole = info.hasCaret || ["AXTextField", "AXTextArea", "AXComboBox", "AXSearchField"].contains(info.role) || (["AXWebArea", "AXGroup"].contains(info.role) && info.value != nil)

        if action != "inspect_field" && info.bundleId == "com.nokalabs.freewill" {
            return (false, jsonEncode([
                "ok": false,
                "error": "Freewill is currently the frontmost app—never dictate into Freewill itself. Ask the user to focus the target app first."
            ]))
        }

        switch action {
        case "inspect_field":
            return (true, jsonEncode([
                "ok": true,
                "frontmost_app": info.appName,
                "bundle_id": info.bundleId,
                "focused_role": info.role,
                "is_text_input": isEditableRole,
                "has_caret": info.hasCaret,
                "placeholder": info.placeholder,
                "current_text": info.value ?? "",
                "selected_text": info.selected ?? ""
            ]))

        case "insert":
            guard !text.isEmpty else {
                return (false, jsonEncode(["ok": false, "error": "`text` is required for insert"]))
            }
            pastePreservingClipboard(text)
            return (true, jsonEncode([
                "ok": true,
                "action": "insert",
                "frontmost_app": info.appName,
                "inserted_chars": text.count
            ]))

        case "replace_selection":
            pastePreservingClipboard(text)
            return (true, jsonEncode([
                "ok": true,
                "action": "replace_selection",
                "frontmost_app": info.appName,
                "inserted_chars": text.count
            ]))

        case "replace_all":
            guard isEditableRole else {
                return (false, jsonEncode([
                    "ok": false,
                    "error": "No editable text input is focused in \(info.appName) (role=\(info.role)). Refused Cmd+A to avoid selecting sidebars or files—ask the user to click into the input box first."
                ]))
            }
            sendCmdShortcut(0) // Cmd+A
            usleep(35_000)
            if text.isEmpty {
                let down = CGEvent(keyboardEventSource: nil, virtualKey: 51, keyDown: true)
                down?.post(tap: .cghidEventTap)
                usleep(16_000)
                let up = CGEvent(keyboardEventSource: nil, virtualKey: 51, keyDown: false)
                up?.post(tap: .cghidEventTap)
            } else {
                pastePreservingClipboard(text)
            }
            return (true, jsonEncode([
                "ok": true,
                "action": "replace_all",
                "frontmost_app": info.appName,
                "new_length": text.count
            ]))

        case "replace_segment":
            guard isEditableRole else {
                return (false, jsonEncode([
                    "ok": false,
                    "error": "No editable text input is focused in \(info.appName) (role=\(info.role)). Ask the user to click into the input box first."
                ]))
            }
            guard !target.isEmpty else {
                return (false, jsonEncode(["ok": false, "error": "`target` text to replace is required"]))
            }
            let current = (info.value != nil && !(info.value!.isEmpty)) ? info.value! : readFieldViaClipboardFallback()
            guard !current.isEmpty else {
                return (false, jsonEncode(["ok": false, "error": "Focused input field is empty or unreadable"]))
            }
            var updated: String? = nil
            if let range = current.range(of: target) {
                updated = current.replacingCharacters(in: range, with: replacement)
            } else if let ciRange = current.range(of: target, options: [.caseInsensitive, .diacriticInsensitive]) {
                updated = current.replacingCharacters(in: ciRange, with: replacement)
            }
            guard let finalDraft = updated else {
                return (false, jsonEncode([
                    "ok": false,
                    "error": "Could not find `\(target)` inside the current field text",
                    "current_text": current
                ]))
            }
            sendCmdShortcut(0) // Cmd+A
            usleep(35_000)
            pastePreservingClipboard(finalDraft)
            return (true, jsonEncode([
                "ok": true,
                "action": "replace_segment",
                "frontmost_app": info.appName,
                "updated_text": finalDraft
            ]))

        case "undo_edit":
            sendCmdShortcut(6) // Cmd+Z
            return (true, jsonEncode(["ok": true, "action": "undo_edit", "frontmost_app": info.appName]))

        default:
            return (false, jsonEncode(["ok": false, "error": "Unknown dictate action `\(action)`"]))
        }
    }
}
