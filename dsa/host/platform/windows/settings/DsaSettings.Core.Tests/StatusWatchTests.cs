using Xunit;

namespace Dsa.Settings.Core.Tests;

public class StatusWatchTests
{
    [Fact]
    public void Nfr3_the_app_follows_one_watch_process_and_reads_each_of_its_lines()
    {
        Assert.Equal(new[] { "status", "--watch" }, StatusWatch.Arguments);

        var status = StatusWatch.Read(
            "{\"event\":\"status\",\"state\":\"Active\",\"start_button\":\"restart\",\"last_reason\":null," +
            "\"update_notice\":\"Android 17 waits for the next start\",\"problem\":null," +
            "\"program_update\":{\"phase\":\"downloading\",\"version\":\"1.1.0\"},\"vm_id\":\"abc\"}");
        Assert.NotNull(status);
        Assert.Equal(StatusNewsKind.Status, status!.Kind);
        Assert.Equal(SessionState.Active, status.Status!.State);
        Assert.Equal("Android 17 waits for the next start", status.Status.UpdateNotice);
        Assert.Equal(ProgramUpdatePhase.Downloading, status.Status.ProgramUpdate!.Phase);

        Assert.Equal(StatusNewsKind.Settings, StatusWatch.Read("{\"event\":\"settings\"}")!.Kind);
        Assert.Equal(StatusNewsKind.AndroidVersions, StatusWatch.Read("{\"event\":\"android_versions\"}")!.Kind);
        var away = StatusWatch.Read("{\"event\":\"unreachable\",\"reason\":\"the pipe is not there\"}");
        Assert.Equal(StatusNewsKind.Unreachable, away!.Kind);
        Assert.Equal("the pipe is not there", away.Reason);

        Assert.Null(StatusWatch.Read("not json"));
        Assert.Null(StatusWatch.Read("{\"event\":\"something new\"}"));
    }

    [Fact]
    public async Task Nfr3_the_general_page_shows_the_status_the_watch_says_without_asking()
    {
        var cli = new CountingCli();
        var general = new GeneralViewModel(new DsaService(cli), new NoText());
        await general.FollowAsync(StatusWatch.Read(
            "{\"event\":\"status\",\"state\":\"Dozing\",\"start_button\":\"restart\"}")!);
        Assert.Equal(0, cli.Runs);
    }

    private sealed class CountingCli : IDsaCli
    {
        public int Runs { get; private set; }

        public Task<CliResult> RunAsync(IReadOnlyList<string> args, CancellationToken cancel = default)
        {
            Runs++;
            return Task.FromResult(new CliResult(1, "", "dsa: not asked in this test"));
        }
    }

    private sealed class NoText : ITextSource
    {
        public string Get(string key) => key;
    }
}
