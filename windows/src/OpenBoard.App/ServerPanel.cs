using System.Text.Json;
using Microsoft.UI.Text;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using OpenBoard.Core;
using Windows.ApplicationModel.DataTransfer;

namespace OpenBoard.App;

/// <summary>
/// The serve and connect half of a client–server board (CLIENT_SERVER.md): this app can serve
/// its own store over HTTP for other boards to connect to, and connect to another board's
/// server. The server runs in this process, so starting it here serves the same store the
/// board shows; the connect half keeps its cursors and syncs on demand.
/// </summary>
internal sealed partial class ServerPanel : UserControl
{
    private readonly ProjectStore store;
    private readonly StackPanel body = Ui.Column(16);
    private readonly TextBlock message = new() { TextWrapping = TextWrapping.Wrap, IsTextSelectionEnabled = true };

    private readonly TextBox bind = new() { Header = "Listen on", PlaceholderText = "127.0.0.1:4242" };
    private readonly TextBox token = new() { Header = "Token", IsReadOnly = true };
    private Button tokenShow = null!;
    private readonly TextBlock serveStatus = new() { TextWrapping = TextWrapping.Wrap, IsTextSelectionEnabled = true };
    private Button serveButton = null!;
    // The two labels Refresh relabels stay put and only their Text changes: replacing a
    // Button's Content outright made the accent buttons stop taking input (v0.4.2 VM check).
    private readonly TextBlock serveLabel = Ui.Text("Start serving", 14, FontWeights.SemiBold, Ui.OnAccent);
    private readonly TextBlock connectLabel = Ui.Text("Connect", 14, FontWeights.SemiBold, Ui.OnAccent);
    private string tokenValue = "";
    private bool tokenShown;

    private readonly TextBox url = new() { Header = "Server URL", PlaceholderText = "http://192.168.0.5:4242" };
    private readonly PasswordBox syncToken = new() { Header = "Token", PlaceholderText = "The server's token" };
    private readonly TextBlock syncStatus = new() { TextWrapping = TextWrapping.Wrap, IsTextSelectionEnabled = true };
    private Button connectButton = null!;
    private bool bindFocused;
    private bool urlFocused;

    public ServerPanel(ProjectStore store)
    {
        this.store = store;
        Content = body;
        body.Children.Add(message);
        body.Children.Add(Serve());
        body.Children.Add(Client());
        bind.GotFocus += (_, _) => bindFocused = true;
        bind.LostFocus += (_, _) => bindFocused = false;
        url.GotFocus += (_, _) => urlFocused = true;
        url.LostFocus += (_, _) => urlFocused = false;
        Loaded += (_, _) => Refresh();
    }

    private FrameworkElement Serve()
    {
        serveButton = Ui.Button("Start serving", () =>
        {
            // Read the control on the UI thread: Run hands the lambda to the thread pool,
            // where TextBox.Text has no affinity and throws (v0.4.3 VM check).
            var address = bind.Text.Trim();
            Run(() => store.ServerStart(address));
        }, accent: true).Id("server-start");
        serveButton.Content = serveLabel;
        tokenShow = Ui.Button("Show", ToggleToken).Id("server-token-show");
        var fields = Ui.Column(10,
            bind.Id("server-bind"),
            Ui.Columns("*,auto,auto,auto", token.Id("server-token"), tokenShow, CopyToken(),
                Ui.Button("New token", () => Run(() => store.ServerRegenerateToken(), result =>
                {
                    tokenValue = Str(result, "token") ?? tokenValue;
                    tokenShown = true;
                    token.Text = tokenValue;
                    tokenShow.Content = Ui.Text("Hide", 14);
                })).Id("server-token-new")),
            serveStatus.Id("server-status"),
            Ui.Row(8, serveButton));
        return Section("Serving this board",
            "Start serves this app's own store over HTTP, on the address above, for other boards to connect to.", fields);
    }

    private FrameworkElement Client()
    {
        connectButton = Ui.Button("Connect", () =>
        {
            // Read the controls on the UI thread, before the hop (see Serve).
            var address = url.Text.Trim();
            var secret = syncToken.Password.Trim();
            Run(() => store.SyncConnect(address, secret), result =>
                message.Text = result.TryGetProperty("bootstrapped", out var bootstrapped) && bootstrapped.GetBoolean()
                    ? "Connected. This board downloaded the server's whole history first."
                    : "Connected.");
        }, accent: true).Id("server-connect");
        connectButton.Content = connectLabel;
        var fields = Ui.Column(10,
            Ui.Row(10, url.Id("server-url"), syncToken.Id("server-sync-token")),
            syncStatus.Id("server-sync-status"),
            Ui.Row(8,
                Ui.Button("Sync now", () => Run(() => store.SyncNow(), report => message.Text = Report(report))).Id("server-sync"),
                connectButton,
                Ui.Button("Disconnect", () => Run(() => store.SyncDisconnect(), _ =>
                    message.Text = "Disconnected. This board's own items stay.")).Id("server-disconnect")));
        return Section("Connect to a server",
            "Any board with its server running can be connected to. A sync pushes this board's items and pulls the other board's.", fields);
    }

    private static FrameworkElement Section(string title, string description, UIElement content) =>
        Ui.Column(8, Ui.Text(title, 18, FontWeights.SemiBold), Ui.Caption(description), content);

    /// <summary>One core call off the UI thread — a sync round can take a while — then a refresh.</summary>
    private async void Run<T>(Func<T> op, Action<T>? after = null)
    {
        IsEnabled = false;
        message.Text = "Working…";
        try
        {
            var result = await Task.Run(op);
            message.Text = "";
            after?.Invoke(result);
            Refresh();
        }
        catch (Exception error) { message.Text = error.Message; }
        finally { IsEnabled = true; }
    }

    private void Refresh()
    {
        try
        {
            var info = store.ServerInfo();
            if (!bindFocused) bind.Text = Str(info, "bind") ?? "127.0.0.1:4242";
            tokenValue = Str(info, "token") ?? "";
            token.Text = tokenShown ? tokenValue : Mask(tokenValue);
            var running = info.TryGetProperty("running", out var value) && value.GetBoolean();
            serveLabel.Text = running ? "Stop" : "Start serving";
            serveStatus.Text = ServeLine(info, running);

            var sync = store.SyncStatus();
            var connected = sync.TryGetProperty("connected", out var answer) && answer.GetBoolean();
            connectLabel.Text = connected ? "Reconnect" : "Connect";
            if (!urlFocused) url.Text = Str(sync, "url") ?? "";
            syncToken.PlaceholderText = connected ? $"Saved · {Str(sync, "token")}" : "The server's token";
            syncStatus.Text = SyncLine(sync, connected);
        }
        catch (CoreException error) { message.Text = error.Message; }
    }

    private static string ServeLine(JsonElement info, bool running)
    {
        if (!running) return "Not serving.";
        var line = $"Serving on {Str(info, "addr") ?? Str(info, "bind")}";
        if (info.TryGetProperty("health", out var health) && health.ValueKind == JsonValueKind.Object)
        {
            line += health.TryGetProperty("ok", out var ok) && ok.GetBoolean()
                ? $" · healthy · feed {Num(health, "feed")}"
                : $" · not answering · {Str(health, "error") ?? "?"}";
        }
        return line;
    }

    private static string SyncLine(JsonElement sync, bool connected)
    {
        if (!connected) return "Not connected. Enter a server URL and its token, then Connect.";
        var line = $"Connected as {Str(sync, "device")} · ";
        if (sync.TryGetProperty("server", out var server) && server.ValueKind == JsonValueKind.Object)
        {
            line += server.TryGetProperty("ok", out var ok) && ok.GetBoolean()
                ? "server healthy"
                : $"server not answering · {Str(server, "error") ?? "?"}";
        }
        return line + $" · pushed at {Num(sync, "push")} · pulled at {Num(sync, "pull")}";
    }

    private static string Report(JsonElement report)
    {
        var line = $"pushed {Num(report, "pushed")} · pulled {Num(report, "pulled")} · applied {Num(report, "applied")}";
        foreach (var (key, word) in new[] { ("older", "older"), ("skipped", "skipped"), ("refused", "refused"), ("renumbered", "renumbered") })
        {
            var count = Num(report, key);
            if (count > 0) line += $" · {count} {word}";
        }
        return line;
    }

    private void ToggleToken()
    {
        tokenShown = !tokenShown;
        token.Text = tokenShown ? tokenValue : Mask(tokenValue);
        tokenShow.Content = Ui.Text(tokenShown ? "Hide" : "Show", 14);
    }

    private Button CopyToken()
    {
        Button button = null!;
        button = Ui.Button("Copy", async () =>
        {
            var package = new DataPackage();
            package.SetText(tokenValue);
            Clipboard.SetContent(package);
            button.Content = Ui.Text("Copied", 14);
            await Task.Delay(1500);
            button.Content = Ui.Text("Copy", 14);
        }).Id("server-token-copy");
        return button;
    }

    private static string Mask(string token) => token.Length <= 4 ? token : token[..4] + "…";

    private static string? Str(JsonElement element, string key) =>
        element.ValueKind == JsonValueKind.Object && element.TryGetProperty(key, out var value) && value.ValueKind != JsonValueKind.Null
            ? value.ToString()
            : null;

    private static long Num(JsonElement element, string key) =>
        element.ValueKind == JsonValueKind.Object && element.TryGetProperty(key, out var value) && value.TryGetInt64(out var number)
            ? number
            : 0;
}