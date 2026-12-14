// Run with: swift tests/ui.swift
// The production document and JS run in a disposable WebKit context without network access.
import AppKit
import WebKit

final class Report: NSObject, WKScriptMessageHandler {
    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        guard let result = message.body as? String else { exit(1) }
        print(result)
        exit(result.hasPrefix("PASS ") ? 0 : 1)
    }
}

let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
func read(_ relativePath: String) throws -> String {
    try String(contentsOf: root.appendingPathComponent(relativePath), encoding: .utf8)
}
let config = WKWebViewConfiguration()
config.websiteDataStore = .nonPersistent()
config.userContentController.add(Report(), name: "result")
config.userContentController.addUserScript(WKUserScript(
    source: try read("tests/fixtures/manager-ui.js"), injectionTime: .atDocumentStart, forMainFrameOnly: true
))
let page = try read("ui/index.html")
    .replacingOccurrences(of: "<head>", with: """
    <head><meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'">
    """)
    .replacingOccurrences(of: #"<script defer src="app.js"></script>"#, with: "")
    .replacingOccurrences(of: "</body>", with: "<script>\(try read("ui/app.js"))</script></body>")

let app = NSApplication.shared
app.setActivationPolicy(.prohibited)
let frame = NSRect(x: 0, y: 0, width: 1040, height: 710)
let window = NSWindow(contentRect: frame, styleMask: .borderless, backing: .buffered, defer: false)
let webView = WKWebView(frame: frame, configuration: config)
window.contentView = webView
window.alphaValue = 0
window.orderBack(nil)
webView.loadHTMLString(page, baseURL: nil)
DispatchQueue.main.asyncAfter(deadline: .now() + 20) {
    print("FAIL WebKit test timed out")
    exit(1)
}
app.run()
