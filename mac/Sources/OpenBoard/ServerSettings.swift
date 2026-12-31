import AppKit
import OpenBoardCore
import SwiftUI

/// Settings › Server: serve this board over HTTP for other boards to connect to, and connect to
/// another board's server. The server runs in the app, like the connectors' scheduler; a sync round
/// runs off the main thread. The serve and client halves are `ServerBridge` (CLIENT_SERVER.md).
struct ServerSettings: View {
    let model: AppModel?
    @ViewState private var info = ServerInfo()
    @ViewState private var status = SyncAnswer()
    @ViewState private var bind = ""
    @ViewState private var url = ""
    @ViewState private var token = ""
    @ViewState private var tokenShown = false
    /// A line under a card: a note with the icon that suits it.
    @ViewState private var note: Note?
    /// What the last round did, shown until the next action.
    @ViewState private var report: Report?
    @ViewState private var loaded = false

    private struct Note: Identifiable {
        let text: String
        let icon: String
        let ok: Bool
        var id: String { text }
    }

    var body: some View {
        Form {
            if let model {
                servingSection(model)
                connectSection(model)
                if let note {
                    Section {
                        Label(note.text, systemImage: note.icon)
                            .foregroundStyle(note.ok ? AnyShapeStyle(.green) : AnyShapeStyle(.secondary))
                            .font(.callout)
                    }
                }
            } else {
                Text("Your data could not be opened.")
                    .foregroundStyle(.secondary)
            }
        }
        .formStyle(.grouped)
        .onAppear {
            if !loaded {
                loaded = true
                reload(model)
            }
        }
    }

    // MARK: — Serving

    private func servingSection(_ model: AppModel) -> some View {
        Section("Serving this board") {
            LabeledContent("Listen on") {
                TextField("127.0.0.1:4242", text: $bind)
                    .textFieldStyle(.roundedBorder)
                    .frame(maxWidth: 260)
            }
            LabeledContent("Token") {
                HStack {
                    Text(tokenShown ? info.token : masked(info.token))
                        .textSelection(.enabled)
                        .foregroundStyle(.secondary)
                    Button("Copy") {
                        NSPasteboard.general.clearContents()
                        NSPasteboard.general.setString(info.token, forType: .string)
                    }
                    if tokenShown {
                        Button("Hide") { tokenShown = false }
                    } else {
                        Button("Show") { tokenShown = true }
                    }
                    Button("New token") {
                        if let fresh = model.serverRegenerateToken() {
                            info.token = fresh
                            tokenShown = true
                            note = Note(text: String(localized: "A running server keeps the token it started with until it restarts."),
                                        icon: "arrow.triangle.2.circlepath", ok: true)
                        }
                        reload(model)
                    }
                }
            }
            LabeledContent(String(localized: "Status")) {
                Text(serveLine)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            HStack {
                if let interfaceNote {
                    Label(interfaceNote, systemImage: "network")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                if info.running {
                    Button(String(localized: "Stop")) {
                        info = model.serverStop() ?? info
                        note = nil
                    }
                } else {
                    Button(String(localized: "Start serving")) {
                        info = model.serverStart(bind: bind) ?? info
                        tokenShown = false
                        note = Note(text: String(localized: "Serving."), icon: "checkmark.circle.fill", ok: true)
                    }
                }
            }
        }
    }

    // MARK: — Connect

    private func connectSection(_ model: AppModel) -> some View {
        Section("Connected server") {
            LabeledContent("Server URL") {
                TextField("http://192.168.0.5:4242", text: $url)
                    .textFieldStyle(.roundedBorder)
                    .frame(maxWidth: 260)
            }
            LabeledContent("Token") {
                TextField("", text: $token, prompt: Text(String(localized: "Token, if the server has one")))
                    .textFieldStyle(.roundedBorder)
                    .frame(maxWidth: 260)
            }
            LabeledContent(String(localized: "Status")) {
                Text(syncLine)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            HStack {
                if let report {
                    Text(report.line)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                if status.connected {
                    Button(String(localized: "Sync now")) {
                        note = nil
                        Task {
                            let result = await model.syncNow()
                            switch result {
                            case .success(let done):
                                report = done
                                note = Note(text: String(localized: "Synced."), icon: "checkmark.circle.fill", ok: true)
                            case .failure(let error):
                                note = Note(text: error.userMessage, icon: "exclamationmark.triangle.fill", ok: false)
                            }
                            reload(model)
                        }
                    }
                }
                if status.connected {
                    Button(String(localized: "Disconnect")) {
                        model.syncDisconnect()
                        report = nil
                        note = Note(text: String(localized: "Disconnected. This board's own items stay."),
                                    icon: "checkmark.circle.fill", ok: true)
                        reload(model)
                    }
                } else {
                    Button(String(localized: "Connect")) {
                        connect(model)
                    }
                    .disabled(url.trimmingCharacters(in: .whitespaces).isEmpty)
                }
            }
        }
    }

    private func connect(_ model: AppModel) {
        let trimmed = url.trimmingCharacters(in: .whitespaces)
        let answer = model.syncConnect(url: trimmed,
                                       token: token.trimmingCharacters(in: .whitespaces).isEmpty ? nil : token)
        guard let answer else {
            note = Note(text: String(localized: "Couldn't read the server settings."), icon: "exclamationmark.triangle.fill", ok: false)
            return
        }
        status = answer
        var text = String(localized: "Connected.")
        if answer.bootstrapped == true { text += String(localized: " This board was empty, so it filled from the server.") }
        if answer.reconnected == true { text += String(localized: " Welcome back.") }
        note = Note(text: text, icon: "checkmark.circle.fill", ok: true)
        reload(model)
    }

    // MARK: — Loading and lines

    private func reload(_ model: AppModel?) {
        guard let model else { return }
        info = model.serverInfo() ?? info
        if bind.isEmpty { bind = info.bind }
        status = model.syncStatus() ?? status
        if url.isEmpty, let saved = status.url { url = saved }
    }

    private var serveLine: String {
        guard info.running else { return String(localized: "Not serving.") }
        let health: String
        if let server = info.health {
            health = server.ok
                ? (server.feed.map { String(localized: "healthy · feed %lld", on: [Int64($0)]) } ?? String(localized: "healthy"))
                : String(localized: "listening, not answering yet")
        } else {
            health = String(localized: "listening, not answering yet")
        }
        return String(localized: "Serving on http://%1$@ · %2$@", on: [info.addr ?? info.bind, health])
    }

    private var syncLine: String {
        guard status.connected else {
            return String(localized: "Not connected. Enter a server URL and its token, then Connect.")
        }
        let health: String
        if let server = status.server, server.ok {
            health = String(localized: "server healthy")
        } else {
            health = String(localized: "server not answering")
        }
        return String(localized: "Connected as %@ · %@ · pushed at %lld · pulled at %lld",
                      on: [status.device ?? "", health, Int64(status.push ?? 0), Int64(status.pull ?? 0)])
    }

    /// A note under Start/Stop when the bind covers every interface, the way the server dialog
    /// reminds about the firewall (ufw).
    private var interfaceNote: String? {
        let bind = info.bind
        guard bind.hasPrefix("0.0.0.0") || bind.hasPrefix("::") || bind == "*" else { return nil }
        let port = bind.split(separator: ":").last.map(String.init) ?? "4242"
        return String(localized: "Listening on every interface, so other devices reach port %@ through the firewall (for ufw: sudo ufw allow %@/tcp).", on: [port, port])
    }

    private func masked(_ token: String) -> String {
        token.count <= 8 ? String(repeating: "•", count: token.count)
            : String(token.prefix(8)) + " " + String(repeating: "•", count: max(token.count - 12, 4))
    }
}