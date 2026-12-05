using System.Text.RegularExpressions;
using System.Xml.Linq;
using Xunit;

namespace Dsa.Settings.Core.Tests;

/// <summary>The About page's boot animation card: it runs the installed app window program with
/// the argument that program takes for the preview, and its texts are there in every interface
/// language. The program itself, and that it starts nothing, is tested where it is written.</summary>
public class BootAnimationPreviewTests
{
    private static readonly XNamespace Ui = "http://schemas.lepo.co/wpfui/2022/xaml";

    /// <summary>The file at <paramref name="relative"/> under the repository's dsa folder.</summary>
    private static string DsaFile(string relative)
    {
        // The tests run from dsa/target/settings/..., outside the source tree.
        for (var dir = new DirectoryInfo(AppContext.BaseDirectory); dir is not null; dir = dir.Parent)
        {
            foreach (var root in new[] { dir.FullName, Path.Combine(dir.FullName, "dsa") })
            {
                var path = Path.Combine(root, relative);
                if (File.Exists(path))
                {
                    return path;
                }
            }
        }
        throw new FileNotFoundException(relative + " was not found above " + AppContext.BaseDirectory);
    }

    [Fact]
    public void Fr17_the_card_runs_the_app_window_program_with_its_preview_argument()
    {
        var core = File.ReadAllText(DsaFile(Path.Combine("host", "core", "src", "compositor", "boot_splash.rs")));
        var declared = Regex.Match(core, "pub const PREVIEW_ARGUMENT: &str = \"([^\"]+)\";");
        Assert.True(declared.Success, "the window program's preview argument was not found");
        Assert.Equal(BootAnimationPreview.Argument, declared.Groups[1].Value);
        Assert.Equal(new[] { BootAnimationPreview.Argument }, BootAnimationPreview.Arguments);

        // The program the installer puts in DSA's folder, where the settings app finds it.
        var installer = File.ReadAllText(DsaFile(Path.Combine("host", "platform", "windows", "installer", "dsa.wxs")));
        Assert.Contains($"Source=\"$(SourceDir)\\{BootAnimationPreview.ProgramName}\"", installer);
        Assert.Equal(Path.Combine(@"C:\Program Files\DSA", "dsa-app-window.exe"),
            BootAnimationPreview.ProgramPath(@"C:\Program Files\DSA"));
    }

    [Fact]
    public void Fr17_the_about_page_has_the_boot_animation_card()
    {
        var page = XDocument.Load(DsaFile(Path.Combine("host", "platform", "windows", "settings", "DsaSettings", "Pages", "AboutPage.xaml")));
        var card = page.Descendants(Ui + "CardAction")
            .SingleOrDefault(c => (string?)c.Attribute("Click") == "OnPlayBootAnimation");
        Assert.NotNull(card);
        Assert.Equal("{l:Text AboutBootAnimationCard.Header}", (string?)card!.Attribute("AutomationProperties.Name"));
        Assert.Equal("{l:Text AboutBootAnimationCard.Description}", (string?)card.Attribute("AutomationProperties.HelpText"));
        // It stands with the page's other cards, before the licences.
        var cards = page.Descendants(Ui + "CardAction").Select(c => (string?)c.Attribute("Click")).ToList();
        Assert.True(cards.IndexOf("OnPlayBootAnimation") < cards.IndexOf("OnOpenLicenses"));
    }

    [Theory]
    [MemberData(nameof(StringTables.Files), MemberType = typeof(StringTables))]
    public void Fr17_the_card_is_named_in_every_interface_language(string file)
    {
        var table = StringTables.Load(file);
        var english = StringTables.Load("Strings.resx");
        foreach (var key in new[] { "AboutBootAnimationCard.Header", "AboutBootAnimationCard.Description" })
        {
            Assert.True(table.TryGetValue(key, out var text) && !string.IsNullOrWhiteSpace(text), $"{file} has no {key}");
            Assert.Equal(StringTables.Holes(english[key]), StringTables.Holes(text!));
            if (file != "Strings.resx")
            {
                Assert.NotEqual(english[key], text);
            }
        }
    }
}
