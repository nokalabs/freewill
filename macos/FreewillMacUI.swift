import AppKit
import CoreGraphics
import Foundation
import Vision

func mainRect() -> CGRect {
    return NSScreen.main?.frame ?? CGRect(x: 0, y: 0, width: 1440, height: 900)
}

func runScreenOCR() {
    let tmpPath = "/tmp/fw_vision_scan.png"
    let task = Process()
    task.executableURL = URL(fileURLWithPath: "/usr/sbin/screencapture")
    task.arguments = ["-x", "-m", tmpPath]
    try? task.run()
    task.waitUntilExit()

    guard let nsImage = NSImage(contentsOfFile: tmpPath),
          let cgImage = nsImage.cgImage(forProposedRect: nil, context: nil, hints: nil) else {
        print("Error: screen capture unavailable (grant Screen Recording permission to Freewill if prompted).")
        return
    }
    try? FileManager.default.removeItem(atPath: tmpPath)

    let screen = mainRect()
    let screenW = screen.width
    let screenH = screen.height

    let frontApp = NSWorkspace.shared.frontmostApplication?.localizedName ?? "Unknown"
    print("Frontmost App: \(frontApp) (Screen \(Int(screenW))x\(Int(screenH)))")

    let req = VNRecognizeTextRequest()
    req.recognitionLevel = .fast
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
        // Vision normalized coordinates have origin at bottom-left; CGEvent mouse coordinates have origin at top-left!
        let cx = Int((box.origin.x + box.size.width * 0.5) * screenW)
        let cy = Int((1.0 - (box.origin.y + box.size.height * 0.5)) * screenH)
        print("[\(cx), \(cy)] \(label)")
        count += 1
        if count >= 90 { break }
    }
}

func postClick(x: Double, y: Double, doubleClick: Bool) {
    let pt = CGPoint(x: x, y: y)
    let move = CGEvent(mouseEventSource: nil, mouseType: .mouseMoved, mouseCursorPosition: pt, mouseButton: .left)
    move?.post(tap: .cghidEventTap)
    usleep(30_000)

    let clicks = doubleClick ? 2 : 1
    for i in 1...clicks {
        let down = CGEvent(mouseEventSource: nil, mouseType: .leftMouseDown, mouseCursorPosition: pt, mouseButton: .left)
        down?.setIntegerValueField(.mouseEventClickState, value: Int64(i))
        down?.post(tap: .cghidEventTap)
        usleep(20_000)
        let up = CGEvent(mouseEventSource: nil, mouseType: .leftMouseUp, mouseCursorPosition: pt, mouseButton: .left)
        up?.setIntegerValueField(.mouseEventClickState, value: Int64(i))
        up?.post(tap: .cghidEventTap)
        usleep(25_000)
    }
    print("Clicked at (\(Int(x)), \(Int(y)))")
}

func typeString(_ text: String) {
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
    let lower = combo.lowercased()
    var flags: CGEventFlags = []
    if lower.contains("cmd") || lower.contains("command") { flags.insert(.maskCommand) }
    if lower.contains("shift") { flags.insert(.maskShift) }
    if lower.contains("opt") || lower.contains("alt") { flags.insert(.maskAlternate) }
    if lower.contains("ctrl") || lower.contains("control") { flags.insert(.maskControl) }

    let keyPart = lower.split(separator: "+").last.map(String.init) ?? lower
    let keyMap: [String: CGKeyCode] = [
        "return": 36, "enter": 36, "tab": 48, "space": 49, "escape": 53, "esc": 53,
        "a": 0, "c": 8, "f": 3, "l": 37, "n": 45, "r": 15, "t": 17, "v": 9, "w": 13
    ]
    guard let code = keyMap[keyPart] else {
        print("Unsupported key `\(keyPart)`")
        return
    }
    let down = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: true)
    down?.flags = flags
    down?.post(tap: .cghidEventTap)
    usleep(15_000)
    let up = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: false)
    up?.flags = flags
    up?.post(tap: .cghidEventTap)
    print("Sent key `\(combo)`")
}

let args = CommandLine.arguments
guard args.count >= 2 else {
    print("Usage: freewill-mac-ui <screen-elements|click|double-click|type|hotkey> [args...]")
    exit(1)
}

switch args[1] {
case "screen-elements":
    runScreenOCR()
case "click":
    if args.count >= 4, let x = Double(args[2]), let y = Double(args[3]) {
        postClick(x: x, y: y, doubleClick: false)
    }
case "double-click":
    if args.count >= 4, let x = Double(args[2]), let y = Double(args[3]) {
        postClick(x: x, y: y, doubleClick: true)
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
