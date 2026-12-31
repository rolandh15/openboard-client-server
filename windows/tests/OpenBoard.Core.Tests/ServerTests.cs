using OpenBoard.Core;
using Xunit;

namespace OpenBoard.Core.Tests;

/// <summary>The serve and client halves of a client–server board, through the dispatch the apps call.</summary>
public class ServerTests
{
    [Fact]
    public void InfoStartsQuietAndRemembersTheBindItServed()
    {
        using var temp = new TempStore();
        var store = temp.Store;
        var info = store.ServerInfo();
        Assert.Equal("127.0.0.1:4242", info.GetProperty("bind").GetString());
        Assert.Equal(32, info.GetProperty("token").GetString()!.Length);
        Assert.False(info.GetProperty("running").GetBoolean());

        // Port 0 lets the operating system pick a free one, so the test never collides with a
        // server another board already runs.
        var started = store.ServerStart("127.0.0.1:0");
        Assert.True(started.GetProperty("running").GetBoolean());
        try
        {
            info = store.ServerInfo();
            Assert.Equal("127.0.0.1:0", info.GetProperty("bind").GetString());
            var addr = info.GetProperty("addr").GetString();
            Assert.NotNull(addr);
            Assert.StartsWith("127.0.0.1:", addr);
            Assert.True(info.GetProperty("health").GetProperty("ok").GetBoolean());
        }
        finally
        {
            Assert.False(store.ServerStop().GetProperty("running").GetBoolean());
        }
        Assert.False(store.ServerInfo().GetProperty("running").GetBoolean());
    }

    [Fact]
    public void RegenerateTokenSwapsTheTokenTheServerAnswersOn()
    {
        using var temp = new TempStore();
        var store = temp.Store;
        var before = store.ServerInfo().GetProperty("token").GetString();
        var after = store.ServerRegenerateToken().GetProperty("token").GetString();
        Assert.NotEqual(before, after);
        Assert.Equal(after, store.ServerInfo().GetProperty("token").GetString());
    }

    [Fact]
    public void StatusReportsUsageAndDisconnectForgetsAConnection()
    {
        using var temp = new TempStore();
        var store = temp.Store;
        var status = store.SyncStatus();
        Assert.False(status.GetProperty("connected").GetBoolean());
        Assert.Contains("openboard connect", status.GetProperty("usage").GetString());
        Assert.True(store.SyncDisconnect());
        Assert.Throws<CoreException>(() => store.SyncNow());
    }

    [Fact]
    public void ABoardConnectsToItsOwnServerAndSyncs()
    {
        using var temp = new TempStore(seeded: true);
        var store = temp.Store;
        var started = store.ServerStart("127.0.0.1:0");
        try
        {
            var addr = started.GetProperty("addr").GetString();
            var token = started.GetProperty("token").GetString();
            var connected = store.SyncConnect($"http://{addr}", token);
            Assert.True(connected.GetProperty("connected").GetBoolean());
            Assert.False(string.IsNullOrEmpty(connected.GetProperty("device").GetString()));

            var report = store.SyncNow();
            Assert.True(report.TryGetProperty("pushed", out _));

            Assert.True(store.SyncStatus().GetProperty("connected").GetBoolean());
            Assert.True(store.SyncDisconnect());
            Assert.False(store.SyncStatus().GetProperty("connected").GetBoolean());
        }
        finally
        {
            store.ServerStop();
        }
    }
}