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
    private var listener: NWListener?
    private let queue = DispatchQueue(label: "com.nokalabs.freewill.native-bridge", qos: .userInitiated)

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

        if path == "/screen-elements" {
            captureAndRunOCR { ok, text in
                reply(ok ? "200 OK" : "403 Forbidden", "text/plain; charset=utf-8", text)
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

    private func mainRect() -> CGRect {
        var r = CGRect(x: 0, y: 0, width: 1440, height: 900)
        if Thread.isMainThread {
            r = NSScreen.main?.frame ?? r
        } else {
            DispatchQueue.main.sync {
                r = NSScreen.main?.frame ?? r
            }
        }
        return r
    }

    private func currentCursorPoint() -> CGPoint {
        var pt = CGPoint.zero
        let work = {
            let loc = NSEvent.mouseLocation
            let screenH = NSScreen.main?.frame.height ?? 900
            pt = CGPoint(x: loc.x, y: screenH - loc.y)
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

    private func captureScreenshotPNG(completion: @escaping (Data?) -> Void) {
        if !CGPreflightScreenCaptureAccess() {
            completion(nil)
            return
        }
        if #available(macOS 14.0, *) {
            SCShareableContent.getExcludingDesktopWindows(false, onScreenWindowsOnly: true) { content, error in
                guard error == nil, let display = content?.displays.first else {
                    completion(nil)
                    return
                }
                let filter = SCContentFilter(display: display, excludingWindows: [])
                let config = SCStreamConfiguration()
                config.width = max(1, Int(display.frame.width))
                config.height = max(1, Int(display.frame.height))
                config.showsCursor = true
                SCScreenshotManager.captureImage(contentFilter: filter, configuration: config) { cgImage, capErr in
                    guard capErr == nil, let img = cgImage else {
                        completion(nil)
                        return
                    }
                    let rep = NSBitmapImageRep(cgImage: img)
                    completion(rep.representation(using: .png, properties: [:]))
                }
            }
        } else {
            completion(nil)
        }
    }

    private func captureAndRunOCR(completion: @escaping (Bool, String) -> Void) {
        if !CGPreflightScreenCaptureAccess() {
            DispatchQueue.main.async { _ = CGRequestScreenCaptureAccess() }
            completion(false, "Error: macOS Screen Recording permission is NOT granted for Freewill. Enable Freewill in System Settings -> Privacy & Security -> Screen Recording (or Settings -> Permissions), then restart Freewill if macOS asks.")
            return
        }

        if #available(macOS 14.0, *) {
            SCShareableContent.getExcludingDesktopWindows(false, onScreenWindowsOnly: true) { [weak self] content, error in
                guard let self = self else { return }
                guard error == nil, let display = content?.displays.first else {
                    let msg = error?.localizedDescription ?? "No display found"
                    completion(false, "Error: live screen capture unavailable (\(msg)). Check Screen Recording permission for Freewill in System Settings -> Privacy & Security -> Screen Recording.")
                    return
                }
                let filter = SCContentFilter(display: display, excludingWindows: [])
                let config = SCStreamConfiguration()
                // Capture at 1x logical point dimensions (4x fewer pixels than Retina) so OCR finishes in ~140ms
                // and coordinates map 1:1 to CGEvent mouse points.
                let dispFrame = display.frame
                config.width = max(1, Int(dispFrame.width))
                config.height = max(1, Int(dispFrame.height))
                config.showsCursor = false

                SCScreenshotManager.captureImage(contentFilter: filter, configuration: config) { cgImage, capErr in
                    guard capErr == nil, let img = cgImage else {
                        let msg = capErr?.localizedDescription ?? "capture failed"
                        completion(false, "Error: live screen capture failed (\(msg)). Check Screen Recording permission for Freewill.")
                        return
                    }
                    self.runVisionOCR(on: img, displayFrame: dispFrame, completion: completion)
                }
            }
        } else {
            completion(false, "Error: macOS 14+ required for ScreenCaptureKit live vision.")
        }
    }

    private func runVisionOCR(on cgImage: CGImage, displayFrame: CGRect, completion: @escaping (Bool, String) -> Void) {
        let screenW = displayFrame.width > 0 ? displayFrame.width : mainRect().width
        let screenH = displayFrame.height > 0 ? displayFrame.height : mainRect().height
        let originX = displayFrame.origin.x
        let originY = displayFrame.origin.y
        let cur = currentCursorPoint()
        let axOk = isAccessibilityTrusted(prompt: false)

        var frontApp = "Unknown"
        DispatchQueue.main.sync {
            frontApp = NSWorkspace.shared.frontmostApplication?.localizedName ?? "Unknown"
        }

        var lines: [String] = []
        lines.append("Frontmost App: \(frontApp) | Screen: \(Int(screenW))x\(Int(screenH)) | Cursor: (\(Int(cur.x)), \(Int(cur.y))) | Accessibility: \(axOk ? "Granted" : "Not granted")")

        let req = VNRecognizeTextRequest()
        req.recognitionLevel = .fast
        req.usesLanguageCorrection = false

        let handler = VNImageRequestHandler(cgImage: cgImage, options: [:])
        do {
            try handler.perform([req])
        } catch {
            completion(false, "Vision OCR error: \(error)")
            return
        }

        if let results = req.results {
            var count = 0
            for obs in results {
                guard let top = obs.topCandidates(1).first else { continue }
                let label = top.string.trimmingCharacters(in: .whitespacesAndNewlines)
                if label.isEmpty { continue }
                let box = obs.boundingBox
                let cx = Int(originX + (box.origin.x + box.size.width * 0.5) * screenW)
                let cy = Int(originY + (1.0 - (box.origin.y + box.size.height * 0.5)) * screenH)
                lines.append("[\(cx), \(cy)] \(label)")
                count += 1
                if count >= 140 { break }
            }
        }
        completion(true, lines.joined(separator: "\n"))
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

        let x = (obj["x"] as? NSNumber)?.doubleValue ?? 0
        let y = (obj["y"] as? NSNumber)?.doubleValue ?? 0
        let x2 = (obj["x2"] as? NSNumber)?.doubleValue ?? x
        let y2 = (obj["y2"] as? NSNumber)?.doubleValue ?? y
        let dx = (obj["dx"] as? NSNumber)?.int32Value ?? 0
        let dy = (obj["dy"] as? NSNumber)?.int32Value ?? -320
        let dwellMs = (obj["dwell_ms"] as? NSNumber)?.intValue ?? 200
        let text = (obj["text"] as? String) ?? ""

        switch action {
        case "move", "hover":
            glideCursor(to: CGPoint(x: x, y: y), steps: 8, durationUs: 55_000)
            if dwellMs > 0 { usleep(useconds_t(min(dwellMs, 2000) * 1000)) }
            return (true, "Moved cursor to (\(Int(x)), \(Int(y)))")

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
            return (true, "\(kind) at (\(Int(x)), \(Int(y)))")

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
