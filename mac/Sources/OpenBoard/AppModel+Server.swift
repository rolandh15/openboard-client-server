import AppKit
import OpenBoardCore

/// The serve and client halves of a client–server board (CLIENT_SERVER.md): this Mac serves its own
/// store over HTTP for other boards to connect to, and connects to another board's server. The
/// server runs in this process, like the connectors' scheduler; a sync round can take a while, so
/// it runs off the main thread.
extension AppModel {
    func serverInfo() -> ServerInfo? {
        attempt { try serverBridge.info() }
    }

    @discardableResult
    func serverStart(bind: String) -> ServerInfo? {
        attempt { try serverBridge.start(bind: bind, token: nil, regenerate: false) }
    }

    @discardableResult
    func serverStop() -> ServerInfo? {
        attempt { try serverBridge.stop() }
    }

    func serverRegenerateToken() -> String? {
        attempt { try serverBridge.regenerateToken() }
    }

    func syncConnect(url: String, token: String?) -> SyncAnswer? {
        attempt { try serverBridge.syncConnect(url: url, token: token) }
    }

    func syncStatus() -> SyncAnswer? {
        attempt { try serverBridge.syncStatus() }
    }

    /// One sync round, off the main thread: it can take a while.
    func syncNow() async -> Result<Report, Error> {
        let bridge = serverBridge
        return await Task.detached { Result { try bridge.syncNow() } }.value
    }

    @discardableResult
    func syncDisconnect() -> Bool? {
        attempt { try serverBridge.syncDisconnect() }
    }

    /// Opens Settings on the Server pane, like `showConnectors`.
    func showServer() {
        defaults.set(SettingsTab.server.rawValue, forKey: SettingKey.settingsTab)
        revealedSetting = SettingEntry.paneID(.server)
        // The app menu's Settings… item; SwiftUI offers no call to open the window from a model.
        let item = NSApp.mainMenu?.items.first?.submenu?.items.first { $0.keyEquivalent == "," }
        if let item, let action = item.action {
            NSApp.sendAction(action, to: item.target, from: item)
        }
    }
}

extension Report {
    /// What one round did, the line the pane shows: pushed, pulled, applied, and the oddities.
    var line: String {
        var text = String(localized: "pushed %lld · pulled %lld · applied %lld",
                          on: [Int64(pushed), Int64(pulled), Int64(applied)])
        for (count, word) in [(older, String(localized: "older")), (skipped, String(localized: "skipped")),
                              (refused, String(localized: "refused")), (renumbered, String(localized: "renumbered"))] where count > 0 {
            text += String(localized: " · %lld %@", on: [Int64(count), word])
        }
        return text
    }
}

/// `String(localized:on:)`, so a format written once takes each argument in place. Not private:
/// the pane beside this file formats with it too. Two guards against overload traps: the
/// arguments are an array, not a variadic (a variadic takes zero values, so every plain
/// `String(localized: "text")` in the app would resolve here and recurse forever), and the
/// format is a `String.LocalizationValue` — the type `String(localized:)` really takes. A plain
/// `String` there picks the LocalizationValue overload and fails to convert; a literal converts
/// at the call site instead.
extension String {
    init(localized format: String.LocalizationValue, on arguments: [CVarArg]) {
        self.init(String(format: String(localized: format), arguments: arguments))
    }
}

extension ServerInfo {
    /// The pane's state before the first load.
    init() { self.init(bind: "", token: "", running: false, addr: nil, health: nil) }
}

extension SyncAnswer {
    /// The pane's state before the first load.
    init() {
        self.init(connected: false, url: nil, device: nil, push: nil, pull: nil, token: nil,
                  bootstrapped: nil, reconnected: nil, server: nil)
    }
}