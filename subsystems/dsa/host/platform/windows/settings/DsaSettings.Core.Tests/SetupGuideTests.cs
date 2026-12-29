using System.Globalization;
using System.Text.RegularExpressions;
using Xunit;

namespace Dsa.Settings.Core.Tests;

/// <summary>The first setup, as <c>dsa first-setup</c> describes it: the way through its steps, what
/// is passed on to be done, how each part went, and that closing it changes nothing else.</summary>
public class SetupGuideTests
{
    private const string Status =
        "{\"due\":true,\"steps\":[" +
        "{\"id\":\"welcome\",\"single\":false,\"scrolls\":false,\"choices\":[]}," +
        "{\"id\":\"google\",\"single\":true,\"scrolls\":false,\"choices\":[" +
        "{\"id\":\"google-play\",\"name\":\"Google Play\",\"recommended\":true,\"unless\":null,\"chosen\":false,\"can\":\"choose\",\"needs_folder\":false}," +
        "{\"id\":\"microg\",\"name\":\"microG\",\"recommended\":false,\"unless\":null,\"chosen\":false,\"can\":\"choose\",\"needs_folder\":false}," +
        "{\"id\":\"no-google\",\"name\":null,\"recommended\":false,\"unless\":null,\"chosen\":false,\"can\":\"choose\",\"needs_folder\":false}]}," +
        "{\"id\":\"stores\",\"single\":false,\"scrolls\":true,\"choices\":[" +
        "{\"id\":\"aurora\",\"name\":\"Aurora Store\",\"recommended\":true,\"unless\":\"google-play\",\"chosen\":false,\"can\":\"choose\",\"needs_folder\":false}," +
        "{\"id\":\"fdroid\",\"name\":\"F-Droid\",\"recommended\":true,\"unless\":\"google-play\",\"chosen\":true,\"can\":\"installed\",\"needs_folder\":false}," +
        "{\"id\":\"epic\",\"name\":\"Epic Games Store\",\"recommended\":false,\"unless\":null,\"chosen\":false,\"can\":\"managed\",\"needs_folder\":false}]}," +
        "{\"id\":\"arm\",\"single\":true,\"scrolls\":false,\"choices\":[" +
        "{\"id\":\"arm-default\",\"name\":\"Digitalis\",\"recommended\":true,\"unless\":null,\"chosen\":true,\"can\":\"choose\",\"needs_folder\":false}," +
        "{\"id\":\"arm-own\",\"name\":null,\"recommended\":false,\"unless\":null,\"chosen\":false,\"can\":\"choose\",\"needs_folder\":true}]}," +
        "{\"id\":\"computer\",\"single\":false,\"scrolls\":false,\"choices\":[" +
        "{\"id\":\"folder-Documents\",\"name\":null,\"recommended\":false,\"unless\":null,\"chosen\":true,\"can\":\"choose\",\"needs_folder\":false}]}," +
        "{\"id\":\"check\",\"single\":false,\"scrolls\":false,\"choices\":[]}]}";

    private const string Nothing = "{\"downloads\":[],\"tasks\":[]}";

    /// <summary>A dsa that prints these lines, and keeps what it was asked.</summary>
    private sealed class FakeWork : IGuideWork
    {
        public Queue<string[]> Runs { get; } = new();
        public List<string> Calls { get; } = new();

        /// <summary>What happens once a line was read.</summary>
        public Action<string>? Read { get; set; }
        public bool Stopped { get; private set; }

        public Task FollowAsync(IReadOnlyList<string> args, Action<string> line, CancellationToken stop)
        {
            Calls.Add(string.Join(" ", args));
            foreach (var said in Runs.Dequeue())
            {
                line(said);
                Read?.Invoke(said);
            }
            Stopped = stop.IsCancellationRequested;
            return Task.CompletedTask;
        }
    }

    private sealed class Named : ITextSource
    {
        public string Get(string key) => key switch
        {
            "FirstSetup_ArmDefault_Named" => "Default ({0})",
            "FirstSetup_Download_Size" => "{0}, {1} MB",
            "FirstSetup_Download" => "from {0}",
            "FirstSetup_Failed" => "not done: {0}",
            "Guide_Working_Percent" => "{0}%",
            _ => key,
        };
    }

    private static async Task<(SetupGuide Guide, FakeCli Cli, FakeWork Work)> OpenAsync()
    {
        CultureInfo.CurrentCulture = CultureInfo.InvariantCulture;
        var cli = new FakeCli().Answer("first-setup status --json", Status).Answer("first-setup close --json", "{\"due\":false}");
        var work = new FakeWork();
        var guide = new SetupGuide(new DsaService(cli), work, new Named());
        await guide.LoadAsync();
        return (guide, cli, work);
    }

    private static GuideChoice Choice(SetupGuide guide, string id) =>
        guide.Steps.SelectMany(step => step.Choices).Single(choice => choice.Id == id);

    private static void Choose(SetupGuide guide, string id, bool on = true) =>
        guide.Steps.Single(step => step.Choices.Any(choice => choice.Id == id)).Choose(Choice(guide, id), on);

    private static async Task ToLastAsync(SetupGuide guide)
    {
        while (!guide.IsLast)
        {
            var before = guide.Current;
            await guide.NextAsync();
            Assert.NotEqual(before, guide.Current);
        }
    }

    [Fact]
    public async Task Fr17_the_first_setup_goes_through_its_steps_and_back()
    {
        var (guide, cli, _) = await OpenAsync();
        cli.Answer("first-setup downloads fdroid arm-default folder-Documents --json", Nothing);
        Assert.Equal("welcome", guide.Current!.Id);
        Assert.False(guide.CanGoBack);
        // A step that was not reached cannot be opened from the list.
        Assert.Equal(new[] { true, false, false, false, false, false }, guide.Entries.Select(entry => entry.CanOpen));
        await guide.OpenAsync(guide.Steps[3]);
        Assert.Equal("welcome", guide.Current!.Id);

        await ToLastAsync(guide);
        Assert.Equal("check", guide.Current!.Id);
        Assert.Equal("FirstSetup_Finish", guide.NextText);
        Assert.Equal(new[] { "Guide_None", "F-Droid", "Default (Digitalis)", "Folder_Documents" }, guide.Summary.Select(line => line.Value));
        await guide.OpenAsync(guide.Steps[1]);
        Assert.Equal("google", guide.Current!.Id);
        Assert.Equal("Guide_Next", guide.NextText);
        await guide.BackAsync();
        Assert.Equal("welcome", guide.Current!.Id);
    }

    [Theory]
    [InlineData(",\"first_setup_due\":true", true)]
    [InlineData(",\"first_setup_due\":false", false)]
    [InlineData("", false)]
    public async Task Fr17_it_opens_by_itself_only_while_the_service_says_it_is_due(string said, bool due)
    {
        var cli = new FakeCli().Answer("settings --json", "{\"render_gpu\":\"display\",\"version\":\"2.0.0\"" + said + "}");
        var vm = new SettingsViewModel(new DsaService(cli), new KeyText());
        Assert.False(vm.FirstSetupDue);
        await vm.LoadAsync();
        Assert.Equal(due, vm.FirstSetupDue);
    }

    [Fact]
    public async Task Fr32_one_of_google_play_and_microg_is_chosen_and_none_beforehand()
    {
        var (guide, _, _) = await OpenAsync();
        Assert.Empty(guide.Steps[1].Chosen);
        Assert.True(Choice(guide, "google-play").IsRecommended);
        // Aurora Store is recommended to somebody who does not take Google Play.
        Assert.True(Choice(guide, "aurora").IsRecommended);
        Choose(guide, "microg");
        Choose(guide, "google-play");
        Assert.Equal("google-play", Assert.Single(guide.Steps[1].Chosen).Id);
        Assert.False(Choice(guide, "aurora").IsRecommended);
        Choose(guide, "no-google");
        Assert.True(Choice(guide, "aurora").IsRecommended);
    }

    [Fact]
    public async Task Fr45_what_is_managed_or_installed_does_not_move()
    {
        var (guide, _, _) = await OpenAsync();
        var epic = Choice(guide, "epic");
        Assert.False(epic.CanChange);
        Assert.Equal("Managed_ByOrganization", epic.Note);
        Choose(guide, "epic");
        Assert.False(epic.IsChosen);
        var fdroid = Choice(guide, "fdroid");
        Assert.Equal("AltStore_Installed", fdroid.Note);
        Choose(guide, "fdroid", false);
        Assert.True(fdroid.IsChosen);
    }

    [Fact]
    public async Task Fr25_the_users_own_translator_needs_its_folder()
    {
        var (guide, cli, work) = await OpenAsync();
        Choose(guide, "arm-own");
        await guide.NextAsync();
        await guide.NextAsync();
        await guide.NextAsync();
        Assert.Equal("arm", guide.Current!.Id);
        await guide.NextAsync();
        Assert.Equal("arm", guide.Current!.Id);
        Assert.Equal("FirstSetup_ArmFolder_Needed", guide.Problem);
        Choice(guide, "arm-own").Take("D:\\my translator");
        cli.Answer("first-setup downloads fdroid arm-own folder-Documents --arm-folder D:\\my translator --json", Nothing);
        await ToLastAsync(guide);
        Assert.Equal("", guide.Problem);
        work.Runs.Enqueue(new[] { "{\"tasks\":[]}", "{\"finished\":true,\"failed\":0,\"canceled\":false}" });
        await guide.NextAsync();
        Assert.Contains("--arm-folder D:\\my translator --cancel-with-input --yes --json", work.Calls[0]);
    }

    [Fact]
    public async Task Fr17_the_last_step_says_what_is_downloaded_from_whom_and_whose_terms_apply()
    {
        var (guide, cli, _) = await OpenAsync();
        Choose(guide, "google-play");
        Choose(guide, "aurora");
        cli.Answer("first-setup downloads google-play aurora fdroid arm-default folder-Documents --json",
            "{\"downloads\":[{\"id\":\"aurora\",\"from\":\"auroraoss.com\",\"size\":null,\"terms_url\":null}," +
            "{\"id\":\"google-play\",\"from\":\"LiteGapps\",\"size\":314572800,\"terms_url\":\"https://policies.google.com/terms\"}]}");
        await ToLastAsync(guide);
        Assert.Equal("FirstSetup_Go", guide.NextText);
        Assert.True(guide.HasDownloads);
        Assert.True(guide.HasTerms);
        Assert.Equal(new[] { "Aurora Store", "Google Play" }, guide.Downloads.Select(download => download.Title));
        Assert.Equal(new[] { "from auroraoss.com", "LiteGapps, 300 MB" }, guide.Downloads.Select(download => download.Detail));
        Assert.Equal(new[] { false, true }, guide.Downloads.Select(download => download.HasTerms));
    }

    [Fact]
    public async Task Fr17_a_part_that_failed_says_why_and_is_done_when_tried_again()
    {
        var (guide, cli, work) = await OpenAsync();
        Choose(guide, "aurora");
        cli.Answer("first-setup downloads aurora fdroid arm-default folder-Documents --json", Nothing);
        await ToLastAsync(guide);
        var percents = new List<string>();
        work.Read = _ => percents.AddRange(guide.Tasks.Where(task => task.IsWorking).Select(task => task.StateText));
        work.Runs.Enqueue(new[]
        {
            "{\"tasks\":[\"computer\",\"aurora\",\"restart\"]}",
            "{\"task\":\"computer\",\"state\":\"working\"}",
            "{\"task\":\"computer\",\"state\":\"done\"}",
            "{\"task\":\"aurora\",\"state\":\"working\",\"percent\":40}",
            "{\"task\":\"aurora\",\"state\":\"failed\",\"problem\":\"the server is away\"}",
            "{\"task\":\"restart\",\"state\":\"not-needed\"}",
            "{\"finished\":true,\"failed\":1,\"canceled\":false}",
        });
        await guide.NextAsync();
        Assert.Equal(new[] { "Guide_Working", "40%" }, percents);
        // A start of Android that nothing needed is not shown.
        Assert.Equal(new[] { "FirstSetup_Computer", "Aurora Store" }, guide.Tasks.Select(task => task.Title));
        Assert.Equal(new[] { "Guide_Done", "not done: the server is away" }, guide.Tasks.Select(task => task.StateText));
        Assert.Equal("FirstSetup_SomeFailed", guide.Result);
        Assert.False(guide.IsDone);
        Assert.Equal("Guide_Retry", guide.NextText);
        Assert.Equal("Guide_Close", guide.LeaveText);

        work.Read = null;
        work.Runs.Enqueue(new[]
        {
            "{\"tasks\":[\"aurora\"]}", "{\"task\":\"aurora\",\"state\":\"done\"}",
            "{\"finished\":true,\"failed\":0,\"canceled\":false}",
        });
        await guide.NextAsync();
        Assert.Equal(work.Calls[0], work.Calls[1]);
        Assert.True(guide.IsDone);
        Assert.False(guide.HasNext);
        Assert.Equal("FirstSetup_AllDone", guide.Result);
    }

    [Fact]
    public async Task Fr17_canceling_stops_the_work_and_says_what_stays()
    {
        var (guide, cli, work) = await OpenAsync();
        cli.Answer("first-setup downloads fdroid arm-default folder-Documents --json", Nothing);
        await ToLastAsync(guide);
        var left = "";
        work.Read = said =>
        {
            if (said.Contains("working"))
            {
                Assert.Equal("CancelButton", guide.LeaveText);
                guide.Stop();
                left = guide.LeaveText;
                Assert.False(guide.CanLeave);
            }
        };
        work.Runs.Enqueue(new[]
        {
            "{\"tasks\":[\"widevine\"]}", "{\"task\":\"widevine\",\"state\":\"working\"}",
            "{\"task\":\"widevine\",\"state\":\"canceled\"}", "{\"finished\":true,\"failed\":0,\"canceled\":true}",
        });
        await guide.NextAsync();
        Assert.True(work.Stopped);
        Assert.Equal("FirstSetup_Stopping", left);
        Assert.Equal("FirstSetup_CanceledText", guide.Result);
        Assert.Equal("Guide_Retry", guide.NextText);
    }

    [Fact]
    public async Task Fr17_closing_it_changes_nothing_but_that_it_does_not_open_by_itself_again()
    {
        var (guide, cli, work) = await OpenAsync();
        Choose(guide, "google-play");
        await guide.NextAsync();
        await guide.LeaveAsync();
        await guide.LeaveAsync();
        Assert.Equal(new[] { "first-setup status --json", "first-setup close --json" }, cli.Calls);
        Assert.Empty(work.Calls);
    }

    [Fact]
    public async Task Fr17_a_dsa_that_ends_in_the_middle_leaves_it_to_be_tried_again()
    {
        var (guide, cli, work) = await OpenAsync();
        cli.Answer("first-setup downloads fdroid arm-default folder-Documents --json", Nothing);
        await ToLastAsync(guide);
        work.Runs.Enqueue(new[] { "{\"tasks\":[\"widevine\"]}", "not json" });
        await guide.NextAsync();
        Assert.False(guide.IsDone);
        Assert.True(guide.HasNext);
    }

    /// <summary>Every store of core's table has a line of its own in every language.</summary>
    [Theory]
    [MemberData(nameof(StringTables.Files), MemberType = typeof(StringTables))]
    public void Fr43_every_store_says_what_it_is_in_every_language(string file)
    {
        var table = StringTables.Load(file);
        var codes = StoreCodes();
        Assert.Contains("accrescent", codes);
        foreach (var code in codes.Where(code => code != "microg"))
        {
            Assert.True(table.TryGetValue("FirstSetup_Store_" + code, out var text) && text.Length > 0,
                $"{file} says nothing of the store {code}");
        }
    }

    private static List<string> StoreCodes()
    {
        for (var dir = new DirectoryInfo(AppContext.BaseDirectory); dir is not null; dir = dir.Parent)
        {
            var source = Path.Combine(dir.FullName, "host", "core", "src", "alt_stores.rs");
            if (File.Exists(source))
            {
                return Regex.Matches(File.ReadAllText(source), "StoreId::\\w+ => \"(\\w+)\",").Cast<Match>()
                    .Select(match => match.Groups[1].Value).ToList();
            }
        }
        throw new FileNotFoundException("alt_stores.rs was not found above " + AppContext.BaseDirectory);
    }

    /// <summary>What the window asks for by a key is in the tables.</summary>
    [Fact]
    public void Fr17_the_words_of_the_first_setup_are_in_the_tables()
    {
        var table = StringTables.Load("Strings.resx");
        var settings = Path.GetDirectoryName(Path.GetDirectoryName(StringTables.Path("Strings.resx")!)!)!;
        var sources = new[]
        {
            Path.Combine(settings, "DsaSettings.Core", "SetupGuide.cs"),
            Path.Combine(settings, "DsaSettings", "GuideWindow.xaml"),
            Path.Combine(settings, "DsaSettings", "GuideWindow.xaml.cs"),
        };
        var keys = sources.SelectMany(source => Regex.Matches(File.ReadAllText(source), "\\b(?:FirstSetup|Guide)_\\w+").Cast<Match>())
            .Select(match => match.Value).Where(key => !key.EndsWith("_", StringComparison.Ordinal)).Distinct().ToList();
        Assert.True(keys.Count > 40);
        Assert.DoesNotContain(keys, key => !table.ContainsKey(key));
    }
}
