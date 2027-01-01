import AppKit
import ApplicationServices
import AVFoundation
import CoreGraphics
import Foundation
import Vision

func mainRect() -> CGRect {
    let b = CGDisplayBounds(CGMainDisplayID())
    return (b.width > 0 && b.height > 0) ? b : CGRect(x: 0, y: 0, width: 1440, height: 900)
}

func currentCursorPoint() -> CGPoint {
    if let loc = CGEvent(source: nil)?.location {
        return loc
    }
    let loc = NSEvent.mouseLocation
    let screenH = mainRect().height
    return CGPoint(x: loc.x, y: screenH - loc.y)
}

func isAccessibilityTrusted(prompt: Bool = false) -> Bool {
    let opts = [kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: prompt] as CFDictionary
    return AXIsProcessTrustedWithOptions(opts)
}

func requireAccessibility() -> Bool {
    if isAccessibilityTrusted(prompt: false) {
        return true
    }
    _ = isAccessibilityTrusted(prompt: true)
    print("Error: macOS Accessibility permission is required for cursor movement, clicks, scrolling, and typing. Enable Freewill in System Settings -> Privacy & Security -> Accessibility, then retry.")
    exit(2)
}

/// Smoothly glides the real macOS cursor from its current position to `target` so hover menus,
/// hidden Dock, tooltips, and web hover states register naturally.
func glideCursor(to target: CGPoint, steps: Int = 12, durationUs: useconds_t = 90_000) {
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
}

func runScreenOCR() {
    // Check live macOS Screen Recording permission first so we NEVER return a blank wallpaper
    // screenshot or trick Monitor into guessing from stale screen context.
    if !CGPreflightScreenCaptureAccess() {
        _ = CGRequestScreenCaptureAccess()
        print("Error: macOS Screen Recording permission is NOT granted for Freewill right now. Do NOT guess or rely on earlier turns — ask the user to enable Screen Recording for Freewill in System Settings -> Privacy & Security -> Screen Recording (or Settings -> Permissions).")
        exit(2)
    }

    let tmpPath = "/tmp/fw_vision_\(UUID().uuidString).png"
    defer { try? FileManager.default.removeItem(atPath: tmpPath) }

    let task = Process()
    task.executableURL = URL(fileURLWithPath: "/usr/sbin/screencapture")
    task.arguments = ["-x", "-m", tmpPath]
    try? task.run()
    task.waitUntilExit()

    guard task.terminationStatus == 0,
          let nsImage = NSImage(contentsOfFile: tmpPath),
          let cgImage = nsImage.cgImage(forProposedRect: nil, context: nil, hints: nil) else {
        print("Error: live screen capture failed (check Screen Recording permission for Freewill).")
        exit(2)
    }

    let screen = mainRect()
    let screenW = screen.width
    let screenH = screen.height
    let cur = currentCursorPoint()
    let axOk = isAccessibilityTrusted(prompt: false)

    let frontApp = NSWorkspace.shared.frontmostApplication?.localizedName ?? "Unknown"
    print("Frontmost App: \(frontApp) | Screen: \(Int(screenW))x\(Int(screenH)) | Cursor: (\(Int(cur.x)), \(Int(cur.y))) | Accessibility: \(axOk ? "Granted" : "Not granted")")

    let req = VNRecognizeTextRequest()
    req.recognitionLevel = .accurate
    req.usesLanguageCorrection = false

    let handler = VNImageRequestHandler(cgImage: cgImage, options: [:])
    do {
        try handler.perform([req])
    } catch {
        print("Vision OCR error: \(error)")
        return
    }

    guard let results = req.results else { return }
    var count = 0
    for obs in results {
        guard let top = obs.topCandidates(1).first else { continue }
        let label = top.string.trimmingCharacters(in: .whitespacesAndNewlines)
        if label.isEmpty { continue }
        let box = obs.boundingBox
        // Vision normalized coordinates have origin at bottom-left; CGEvent mouse coordinates have origin at top-left.
        let cx = Int((box.origin.x + box.size.width * 0.5) * screenW)
        let cy = Int((1.0 - (box.origin.y + box.size.height * 0.5)) * screenH)
        print("[\(cx), \(cy)] \(label)")
        count += 1
        if count >= 160 { break }
    }
}

func postMove(x: Double, y: Double, dwellMs: Int) {
    guard requireAccessibility() else { return }
    let pt = CGPoint(x: x, y: y)
    glideCursor(to: pt, steps: 14, durationUs: 110_000)
    if dwellMs > 0 {
        usleep(useconds_t(min(dwellMs, 3000) * 1000))
    }
    print("Moved cursor to (\(Int(x)), \(Int(y)))")
}

func postClick(x: Double, y: Double, doubleClick: Bool, rightClick: Bool) {
    guard requireAccessibility() else { return }
    let pt = CGPoint(x: x, y: y)
    glideCursor(to: pt, steps: 10, durationUs: 70_000)
    usleep(25_000)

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
    print("\(kind) at (\(Int(x)), \(Int(y)))")
}

func postDrag(x1: Double, y1: Double, x2: Double, y2: Double) {
    guard requireAccessibility() else { return }
    let start = CGPoint(x: x1, y: y1)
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
    print("Dragged from (\(Int(x1)), \(Int(y1))) to (\(Int(x2)), \(Int(y2)))")
}

func postScroll(dx: Int32, dy: Int32, x: Double?, y: Double?) {
    guard requireAccessibility() else { return }
    if let px = x, let py = y {
        glideCursor(to: CGPoint(x: px, y: py), steps: 8, durationUs: 50_000)
        usleep(20_000)
    }
    // Split into smooth increments so browsers and macOS lists scroll naturally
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
    print("Scrolled (dx=\(dx), dy=\(dy))")
}

func typeString(_ text: String) {
    guard requireAccessibility() else { return }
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
    print("Typed \(text.count) characters")
}

func sendHotkey(_ combo: String) {
    guard requireAccessibility() else { return }
    let lower = combo.lowercased().trimmingCharacters(in: .whitespacesAndNewlines)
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
        print("Unsupported key `\(keyPart)`")
        return
    }
    let down = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: true)
    down?.flags = flags
    down?.post(tap: .cghidEventTap)
    usleep(18_000)
    let up = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: false)
    up?.flags = flags
    up?.post(tap: .cghidEventTap)
    print("Sent key `\(combo)`")
}

let args = CommandLine.arguments
guard args.count >= 2 else {
    print("Usage: freewill-mac-ui <status|prompt-accessibility|screen-elements|move|click|double-click|right-click|drag|scroll|type|hotkey> [args...]")
    exit(1)
}

switch args[1] {
case "status":
    let ax = isAccessibilityTrusted(prompt: false)
    let sr = CGPreflightScreenCaptureAccess()
    let mic = AVCaptureDevice.authorizationStatus(for: .audio) == .authorized
    let trash = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent(".Trash")
    let files = ((try? FileManager.default.contentsOfDirectory(atPath: trash.path)) != nil)
    print("{\"accessibility\":\(ax ? "true" : "false"),\"screen_recording\":\(sr ? "true" : "false"),\"microphone\":\(mic ? "true" : "false"),\"automation\":false,\"files_access\":\(files ? "true" : "false")}")
case "prompt-accessibility":
    let ok = isAccessibilityTrusted(prompt: true)
    if !ok, let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility") {
        NSWorkspace.shared.open(url)
    }
    print("{\"accessibility\":\(ok ? "true" : "false")}")
case "prompt-screen-recording":
    let ok = CGRequestScreenCaptureAccess()
    if !ok, let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture") {
        NSWorkspace.shared.open(url)
    }
    print("{\"screen_recording\":\(ok ? "true" : "false")}")
case "prompt-microphone":
    if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone") {
        NSWorkspace.shared.open(url)
    }
    print("{\"ok\":true}")
case "prompt-automation":
    if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_Automation") {
        NSWorkspace.shared.open(url)
    }
    print("{\"ok\":true}")
case "prompt-files-access":
    if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles") {
        NSWorkspace.shared.open(url)
    }
    print("{\"ok\":true}")
case "screen-elements":
    runScreenOCR()
case "move", "hover":
    if args.count >= 4, let x = Double(args[2]), let y = Double(args[3]) {
        let dwell = args.count >= 5 ? (Int(args[4]) ?? 180) : 180
        postMove(x: x, y: y, dwellMs: dwell)
    }
case "click":
    if args.count >= 4, let x = Double(args[2]), let y = Double(args[3]) {
        postClick(x: x, y: y, doubleClick: false, rightClick: false)
    }
case "double-click":
    if args.count >= 4, let x = Double(args[2]), let y = Double(args[3]) {
        postClick(x: x, y: y, doubleClick: true, rightClick: false)
    }
case "right-click":
    if args.count >= 4, let x = Double(args[2]), let y = Double(args[3]) {
        postClick(x: x, y: y, doubleClick: false, rightClick: true)
    }
case "drag":
    if args.count >= 6,
       let x1 = Double(args[2]), let y1 = Double(args[3]),
       let x2 = Double(args[4]), let y2 = Double(args[5]) {
        postDrag(x1: x1, y1: y1, x2: x2, y2: y2)
    }
case "scroll":
    if args.count >= 4, let dx = Int32(args[2]), let dy = Int32(args[3]) {
        let px = args.count >= 6 ? Double(args[4]) : nil
        let py = args.count >= 6 ? Double(args[5]) : nil
        postScroll(dx: dx, dy: dy, x: px, y: py)
    }
case "type":
    if args.count >= 3 {
        typeString(args.dropFirst(2).joined(separator: " "))
    }
case "hotkey":
    if args.count >= 3 {
        sendHotkey(args[2])
    }
default:
    print("Unknown subcommand \(args[1])")
}
