using System.Text.RegularExpressions;
using System.Xml.Linq;
using Dsa.Setup;
using Xunit;
using SetupText = Dsa.Setup.Text;

namespace Dsa.Settings.Core.Tests;

/// <summary>Cancelling setup after Install: a cancel at any time stops the run (while planning
/// the engine never applies), "Stop setup?" holds the engine until it is answered, a stop that
/// comes after the engine finished is said rather than lost, and the virtualization question can
/// cancel setup.</summary>
[Collection(nameof(SetupLanguage))]
public class Fr1SetupCancelTests
{
    private static SetupRun Planning()
    {
        var run = new SetupRun();
        run.BeginPreparing();
        Assert.True(run.BeginPlanning());
        return run;
    }

    private static SetupRun Applying()
    {
        var run = Planning();
        Assert.True(run.BeginApplying());
        return run;
    }

    [Fact]
    public void Fr1_a_cancel_while_planning_stops_the_run_before_it_applies()
    {
        // The owner's report: Install, a frozen window, Cancel, and DSA installed anyway. The
        // cancel came while the engine planned and was dropped, and planning went on to apply.
        var run = Planning();
        Assert.Equal(CancelStep.Stopping, run.Cancel());
        Assert.True(run.Canceled);
        Assert.False(run.BeginApplying());
        // Escape or the close button again changes nothing; the window waits for the engine.
        Assert.Equal(CancelStep.AlreadyStopping, run.Cancel());
        Assert.Equal(RunPhase.Planning, run.Phase);
        run.Finished();
        Assert.Equal(CancelStep.Close, run.Cancel());
    }

    [Fact]
    public void Fr1_a_cancel_before_planning_asks_nothing_of_the_engine()
    {
        var run = new SetupRun();
        // The first screens: nothing runs, and the window simply closes.
        Assert.Equal(CancelStep.Close, run.Cancel());
        run.BeginPreparing();
        Assert.Equal(CancelStep.Ended, run.Cancel());
        Assert.Equal(RunPhase.Done, run.Phase);
        Assert.False(run.BeginPlanning());
    }

    [Fact]
    public async Task Fr1_stop_setup_holds_the_engine_until_it_is_answered()
    {
        var run = Applying();
        Assert.False(run.Hold());
        Assert.Equal(CancelStep.Ask, run.Cancel());
        Assert.True(run.Asking);
        // The engine's next callback waits for the answer instead of going on behind the question.
        var callback = Task.Run(() => run.Hold());
        Assert.False(callback.IsCompleted);
        Assert.Equal(CancelStep.AlreadyStopping, run.Cancel());
        run.Answer(stop: true);
        Assert.Same(callback, await Task.WhenAny(callback, Task.Delay(TimeSpan.FromSeconds(30))));
        Assert.True(await callback);
        Assert.False(run.Asking);
    }

    [Fact]
    public async Task Fr1_no_to_stop_setup_lets_the_engine_go_on()
    {
        var run = Applying();
        Assert.Equal(CancelStep.Ask, run.Cancel());
        var callback = Task.Run(() => run.Hold());
        run.Answer(stop: false);
        Assert.Same(callback, await Task.WhenAny(callback, Task.Delay(TimeSpan.FromSeconds(30))));
        Assert.False(await callback);
        Assert.False(run.Canceled);
        // The user can ask again later.
        Assert.Equal(CancelStep.Ask, run.Cancel());
        run.Answer(stop: false);
    }

    [Fact]
    public void Fr1_a_stop_after_the_engine_finished_is_said_not_lost()
    {
        var run = Applying();
        Assert.Equal(CancelStep.Ask, run.Cancel());
        run.Answer(stop: true);
        // The package had finished: success with a stop asked is a stop that came too late.
        Assert.True(run.CancelTooLate(0));
        Assert.True(run.CancelTooLate(3010));
        // A stop that rolled the package back is an ordinary cancel.
        Assert.False(run.CancelTooLate(unchecked((int)0x80070642)));
        Assert.False(Applying().CancelTooLate(0));
    }

    [Fact]
    public async Task Fr1_finishing_lets_a_held_engine_go()
    {
        // A window that fails with the question open must not leave the engine waiting.
        var run = Applying();
        Assert.Equal(CancelStep.Ask, run.Cancel());
        var callback = Task.Run(() => run.Hold());
        run.Finished();
        Assert.Same(callback, await Task.WhenAny(callback, Task.Delay(TimeSpan.FromSeconds(30))));
    }

    [Fact]
    public void Fr1_the_virtualization_question_can_cancel_setup()
    {
        var offered = new[] { VirtualizationOffer.FeatureCause };
        Assert.True(VirtualizationOffer.Installs(VirtualizationChoice.TurnOnAndInstall));
        Assert.True(VirtualizationOffer.Installs(VirtualizationChoice.InstallWithoutTurningOn));
        Assert.False(VirtualizationOffer.Installs(VirtualizationChoice.CancelSetup));
        Assert.Equal(VirtualizationOffer.FeatureCause, VirtualizationOffer.PropertyValue(true, "0", offered,
            VirtualizationOffer.Agreed(VirtualizationChoice.TurnOnAndInstall)));
        Assert.Equal(VirtualizationOffer.No, VirtualizationOffer.PropertyValue(true, "0", offered,
            VirtualizationOffer.Agreed(VirtualizationChoice.InstallWithoutTurningOn)));
        Assert.False(VirtualizationOffer.Agreed(VirtualizationChoice.CancelSetup));
    }

    [Theory]
    [MemberData(nameof(Fr17SetupLanguageTests.Languages), MemberType = typeof(Fr17SetupLanguageTests))]
    public void Fr1_the_virtualization_question_names_three_choices_in_every_language(string tag)
    {
        var before = SetupText.Language;
        try
        {
            SetupText.Language = UiLanguage.FromTag(tag)!;
            var labels = new[]
            {
                SetupText.VirtualizationTurnOnButton,
                SetupText.VirtualizationInstallWithoutButton,
                SetupText.VirtualizationCancelSetupButton,
            };
            Assert.All(labels, l => Assert.False(string.IsNullOrWhiteSpace(l)));
            Assert.Equal(3, labels.Distinct().Count());
            // The question no longer speaks of Yes and No, which its buttons do not say.
            Assert.DoesNotContain("No", SetupText.VirtualizationAsk.Split(' ', '.', ','));
            Assert.False(string.IsNullOrWhiteSpace(SetupText.CancelTooLate));
        }
        finally
        {
            SetupText.Language = before;
        }
    }

    [Fact]
    public void Fr1_the_korean_question_uses_the_words_the_owner_chose()
    {
        var before = SetupText.Language;
        try
        {
            SetupText.Language = UiLanguage.FromTag("ko")!;
            Assert.Equal("켜고 설치", SetupText.VirtualizationTurnOnButton);
            Assert.Equal("켜지 않고 설치", SetupText.VirtualizationInstallWithoutButton);
            Assert.Equal("설치 취소", SetupText.VirtualizationCancelSetupButton);
        }
        finally
        {
            SetupText.Language = before;
        }
    }

    private static string Find(string relative)
    {
        string[] candidates = { Path.Combine("..", relative), Path.Combine("host", "platform", "windows", relative) };
        for (var dir = new DirectoryInfo(AppContext.BaseDirectory); dir is not null; dir = dir.Parent)
        {
            var found = candidates.Select(r => Path.Combine(dir.FullName, r)).FirstOrDefault(File.Exists);
            if (found is not null)
            {
                return found;
            }
        }
        throw new FileNotFoundException(relative + " was not found above " + AppContext.BaseDirectory);
    }

    private static string Setup(string file) => File.ReadAllText(Find(Path.Combine("installer", "setup-ui", file)));

    [Fact]
    public void Fr1_install_reads_virtualization_off_the_window_thread()
    {
        // 1.0.1 read it with WMI on the window's thread after Install, and the window froze for
        // seconds while the cancels the user pressed piled up.
        var source = Setup("SetupApplication.cs");
        var reads = Regex.Matches(source, @"VirtualizationCheck\.Read\(").Cast<Match>().ToList();
        Assert.Single(reads);
        var worker = source.LastIndexOf("Task.Run(", reads[0].Index, StringComparison.Ordinal);
        Assert.True(worker >= 0, "the reading is not on a worker thread");
        Assert.DoesNotContain("Thread.Sleep", source);
    }

    [Fact]
    public void Fr1_every_button_press_is_logged_with_its_screen()
    {
        var xaml = XDocument.Parse(Setup("MainWindow.xaml"));
        var handlers = xaml.Descendants()
            .Select(e => (string?)e.Attribute("Click"))
            .Where(h => h is not null)
            .Distinct()
            .ToList();
        Assert.True(handlers.Count >= 10, "the window has only " + handlers.Count + " button handlers");
        var code = Setup("MainWindow.xaml.cs");
        foreach (var handler in handlers)
        {
            var body = Regex.Match(code, @"private void " + handler + @"\(object sender, RoutedEventArgs e\)\s*\{\s*(?<first>[^\r\n]*)");
            Assert.True(body.Success, handler + " was not found");
            Assert.Equal("this.Pressed(sender);", body.Groups["first"].Value.Trim());
        }
        Assert.Contains("on the \" + this.screen + \" screen", code);
    }
}
