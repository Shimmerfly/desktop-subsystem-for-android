using System.Text.Json;
using System.Xml.Linq;
using Xunit;

namespace Dsa.Settings.Core.Tests;

/// <summary>The General page's bar says what happened in a plain sentence. What the service
/// reported, which can hold a whole HCS document, stays behind the details.</summary>
public class StopReasonTextTests
{
    private const string HcsDocument =
        "{\"Error\":-2147024809,\"ErrorMessage\":\"The parameter is incorrect.\",\"Attribution\":[{\"Memory\":{\"SizeInMB\":4096}}]}";

    private static async Task<GeneralViewModel> General(string reason)
    {
        var status = JsonSerializer.Serialize(new { state = "Stopped", last_reason = reason, update_notice = (string?)null });
        var vm = new GeneralViewModel(new DsaService(new FakeCli().Answer("status --json", status)), new KeyText());
        await vm.RefreshAsync();
        return vm;
    }

    [Theory]
    [InlineData("0x80370102", "LastReason_Virtualization")]
    [InlineData("0xc0351000", "LastReason_Virtualization")]
    [InlineData("0x80070057", "LastReason_InvalidConfiguration")]
    [InlineData("0x8037010d", "LastReason_InvalidConfiguration")]
    [InlineData("0x8007000e", "LastReason_OutOfMemory")]
    [InlineData("0x80070008", "LastReason_OutOfMemory")]
    [InlineData("0x800705aa", "LastReason_OutOfMemory")]
    [InlineData("0x800705af", "LastReason_OutOfMemory")]
    [InlineData("0x80070070", "LastReason_Disk")]
    [InlineData("0x80070027", "LastReason_Disk")]
    [InlineData("0x80070017", "LastReason_Disk")]
    [InlineData("0x8007045d", "LastReason_Disk")]
    [InlineData("0x80004005", "LastReason_General")]
    public async Task Fr17_each_mapped_code_gets_its_sentence(string code, string key)
    {
        var reason = $"the guest did not start: HcsStartComputeSystem failed (HRESULT {code}): {HcsDocument}";
        var vm = await General(reason);
        Assert.Equal(key, vm.LastReason);
        Assert.Equal(reason, vm.LastReasonDetail);
    }

    [Theory]
    [InlineData("stopped on request", "LastReason_Requested")]
    [InlineData("DSA 1.2.3 is being installed; start Android again when the service has restarted", "LastReason_Updating")]
    [InlineData("the guest did not start: the Host Compute System is not available (x); turn on the Windows feature", "LastReason_Virtualization")]
    [InlineData("the agent did not connect to the control channel within 300.0 s", "LastReason_TimedOut")]
    [InlineData("the control channel was lost: reset", "LastReason_Lost")]
    [InlineData("the guest did not start: no space left on device", "LastReason_Disk")]
    [InlineData("the Android VM exited during boot", "LastReason_General")]
    public async Task Fr17_each_known_account_gets_its_sentence(string reason, string key)
    {
        Assert.Equal(key, (await General(reason)).LastReason);
    }

    [Theory]
    // #1065: HCS refused the VM on every attempt because no hypervisor ran.
    [InlineData("HcsCreateComputeSystem failed (HRESULT 0x80370102): {\"ErrorEvents\":[{\"Message\":\"Cannot create system 'dsa-android' since Hyper-V is not installed on the host.\"}]} (on all 3 attempts, with and without shared memory)")]
    // The service found at its start that no hypervisor runs.
    [InlineData("the hypervisor is not running on this computer, so virtualization is off")]
    // HCS's words without the code.
    [InlineData("Cannot create system 'dsa-android' since Hyper-V is not installed on the host.")]
    public async Task Fr14_a_host_problem_from_virtualization_being_off_says_how_to_turn_it_on(string why)
    {
        var reason = StopReasonText.HostPrefix + why;
        var vm = await General(reason);
        Assert.Equal(StopReasonText.Virtualization, vm.LastReason);
        Assert.Equal(reason, vm.LastReasonDetail);
    }

    [Theory]
    [MemberData(nameof(StringTables.Files), MemberType = typeof(StringTables))]
    public void Fr14_every_language_names_the_three_causes_of_virtualization_being_off(string file)
    {
        // The firmware's virtualization, the Windows feature, and the boot configuration.
        var text = TableText.Of(file).Get(StopReasonText.Virtualization);
        foreach (var words in new[] { "VT-x", "AMD-V", "UEFI/BIOS", "Windows", "hypervisorlaunchtype Off", "bcdedit /set hypervisorlaunchtype auto" })
        {
            Assert.True(text.Contains(words, StringComparison.Ordinal), $"{file} lacks {words}: {text}");
        }
    }

    private static async Task<GeneralViewModel> General(string reason, string[]? causes)
    {
        var status = JsonSerializer.Serialize(new { state = "Stopped", last_reason = reason, virtualization_causes = causes });
        var vm = new GeneralViewModel(new DsaService(new FakeCli().Answer("status --json", status)), new KeyText());
        await vm.RefreshAsync();
        return vm;
    }

    /// <summary>The cause names of <c>dsa status --json</c>, with their sentences.</summary>
    public static IEnumerable<object[]> Causes() => new[]
    {
        new object[] { "firmware_virtualization_off", StopReasonText.VirtualizationFirmware },
        new object[] { "vm_platform_feature_off", StopReasonText.VirtualizationFeature },
        new object[] { "hypervisor_launch_off", StopReasonText.VirtualizationLaunchOff },
    };

    private static readonly string[] CauseSentences =
    {
        StopReasonText.VirtualizationFirmware, StopReasonText.VirtualizationFeature, StopReasonText.VirtualizationLaunchOff,
    };

    [Fact]
    public async Task Fr14_the_general_page_names_only_the_causes_the_service_found()
    {
        // #1065: only the boot configuration kept the hypervisor from starting.
        var reason = StopReasonText.HostPrefix + "HcsCreateComputeSystem failed (HRESULT 0x80370102) [virtualization: firmware=on, platform_feature=on, hypervisor_launch=off, hypervisor_running=no]";
        var vm = await General(reason, new[] { "hypervisor_launch_off" });
        Assert.Equal("one: LastReason_VirtualizationLaunchOff", vm.LastReason);
        Assert.Equal(reason, vm.LastReasonDetail);
        vm = await General(reason, new[] { "firmware_virtualization_off", "hypervisor_launch_off" });
        Assert.Equal("two: LastReason_VirtualizationFirmware | LastReason_VirtualizationLaunchOff", vm.LastReason);
        // A service that names all three, none, or one this app does not know: the three causes.
        foreach (var causes in new[]
        {
            null,
            Array.Empty<string>(),
            new[] { "firmware_virtualization_off", "vm_platform_feature_off", "hypervisor_launch_off" },
            new[] { "a_cause_from_a_newer_service" },
        })
        {
            Assert.Equal(StopReasonText.Virtualization, (await General(reason, causes)).LastReason);
        }
    }

    [Theory]
    [MemberData(nameof(StringTables.Files), MemberType = typeof(StringTables))]
    public void Fr14_each_cause_found_is_named_alone_in_every_language(string file)
    {
        var text = TableText.Of(file);
        foreach (var cause in Causes())
        {
            var (name, key) = ((string)cause[0], (string)cause[1]);
            var shown = StopReasonText.VirtualizationText(text, new[] { name });
            Assert.Contains(text.Get(key), shown, StringComparison.Ordinal);
            foreach (var other in CauseSentences.Where(other => other != key))
            {
                Assert.DoesNotContain(text.Get(other), shown, StringComparison.Ordinal);
            }
            Assert.NotEqual(text.Get(StopReasonText.Virtualization), shown);
            Assert.DoesNotContain("{", shown, StringComparison.Ordinal);
            Assert.DoesNotContain("1. ", shown, StringComparison.Ordinal);
        }
        // #1065's case: the bcdedit step, and neither the firmware's nor the feature's.
        var launchOff = StopReasonText.VirtualizationText(text, new[] { "hypervisor_launch_off" });
        Assert.Contains("bcdedit /set hypervisorlaunchtype auto", launchOff, StringComparison.Ordinal);
        Assert.DoesNotContain("UEFI/BIOS", launchOff, StringComparison.Ordinal);
        Assert.DoesNotContain("VT-x", launchOff, StringComparison.Ordinal);
        var firmwareOff = StopReasonText.VirtualizationText(text, new[] { "firmware_virtualization_off" });
        Assert.Contains("UEFI/BIOS", firmwareOff, StringComparison.Ordinal);
        Assert.DoesNotContain("bcdedit", firmwareOff, StringComparison.Ordinal);
        var featureOff = StopReasonText.VirtualizationText(text, new[] { "vm_platform_feature_off" });
        Assert.DoesNotContain("UEFI/BIOS", featureOff, StringComparison.Ordinal);
        Assert.DoesNotContain("bcdedit", featureOff, StringComparison.Ordinal);
        // Two causes, numbered, in the order given.
        var two = StopReasonText.VirtualizationText(text, new[] { "firmware_virtualization_off", "hypervisor_launch_off" });
        var first = two.IndexOf("1. " + text.Get(StopReasonText.VirtualizationFirmware), StringComparison.Ordinal);
        var second = two.IndexOf("2. " + text.Get(StopReasonText.VirtualizationLaunchOff), StringComparison.Ordinal);
        Assert.True(first >= 0 && second > first, $"{file}: {two}");
        Assert.DoesNotContain(text.Get(StopReasonText.VirtualizationFeature), two, StringComparison.Ordinal);
        // Nothing known: the three causes.
        Assert.Equal(text.Get(StopReasonText.Virtualization), StopReasonText.VirtualizationText(text, null));
    }

    [Theory]
    [MemberData(nameof(StringTables.Files), MemberType = typeof(StringTables))]
    public void Fr14_every_language_has_each_virtualization_cause_sentence(string file)
    {
        var strings = Strings(file);
        foreach (var key in StopReasonText.VirtualizationKeys)
        {
            Assert.True(strings.ContainsKey(key), $"{file} has no {key}");
            Assert.DoesNotContain("0x", strings[key]);
            Assert.DoesNotContain(((char)0x2014).ToString(), strings[key]);
        }
        Assert.Contains("{0}", strings[StopReasonText.VirtualizationOne]);
        Assert.DoesNotContain("{1}", strings[StopReasonText.VirtualizationOne]);
        Assert.Contains("{0}", strings[StopReasonText.VirtualizationTwo]);
        Assert.Contains("{1}", strings[StopReasonText.VirtualizationTwo]);
        foreach (var words in new[] { "VT-x", "AMD-V", "UEFI/BIOS" })
        {
            Assert.Contains(words, strings[StopReasonText.VirtualizationFirmware]);
        }
        Assert.Contains("Windows", strings[StopReasonText.VirtualizationFeature]);
        Assert.Contains("hypervisorlaunchtype Off", strings[StopReasonText.VirtualizationLaunchOff]);
        Assert.Contains("bcdedit /set hypervisorlaunchtype auto", strings[StopReasonText.VirtualizationLaunchOff]);
        if (file != "Strings.resx")
        {
            var english = Strings("Strings.resx");
            foreach (var key in StopReasonText.VirtualizationKeys)
            {
                Assert.NotEqual(english[key], strings[key]);
            }
        }
    }

    [Fact]
    public async Task Fr14_a_start_the_host_refused_reads_as_a_host_problem()
    {
        var reason = StopReasonText.HostPrefix + "HcsCreateComputeSystem failed (HRESULT 0x803b0014)";
        var vm = await General(reason);
        Assert.Equal(StopReasonText.Host, vm.LastReason);
        Assert.Equal(reason, vm.LastReasonDetail);
    }

    [Fact]
    public async Task Fr17_raw_json_never_reaches_the_bars_visible_text()
    {
        var vm = await General($"HcsStartComputeSystem failed, 0x80070057 {HcsDocument}");
        Assert.True(vm.HasLastReason);
        Assert.Equal("LastReason_InvalidConfiguration", vm.LastReason);
        Assert.DoesNotContain("{", vm.LastReason);
        Assert.DoesNotContain("0x", vm.LastReason);
        Assert.True(vm.HasLastReasonDetail);
        Assert.Contains(HcsDocument, vm.LastReasonDetail);
    }

    [Fact]
    public async Task Fr17_settings_in_the_hcs_document_do_not_read_as_the_failure()
    {
        // The document names Memory, which is a setting there and not what went wrong.
        var vm = await General($"the guest did not start: {HcsDocument}");
        Assert.Equal("LastReason_General", vm.LastReason);
    }

    [Fact]
    public async Task Fr17_a_hex_address_in_the_guest_console_is_not_an_error_code()
    {
        var vm = await General("the Android VM exited during boot\nlast console lines:\n  at 0x80070070");
        Assert.Equal("LastReason_General", vm.LastReason);
    }

    [Fact]
    public async Task Fr17_a_stop_on_request_has_no_details_to_show()
    {
        var vm = await General("stopped on request");
        Assert.False(vm.HasLastReasonDetail);
        Assert.Equal("", vm.LastReasonDetail);
    }

    private static Dictionary<string, string> Strings(string file)
    {
        // The tests run from dsa/target/settings/..., outside the source tree, so each folder
        // above is tried both as the settings folder and as the repository's dsa folder.
        string[] relative = { Path.Combine("DsaSettings", file),
            Path.Combine("host", "platform", "windows", "settings", "DsaSettings", file) };
        string? found = null;
        for (var dir = new DirectoryInfo(AppContext.BaseDirectory); dir is not null && found is null; dir = dir.Parent)
        {
            found = relative.Select(r => Path.Combine(dir.FullName, r)).FirstOrDefault(File.Exists);
        }
        Assert.True(found is not null, file + " was not found above " + AppContext.BaseDirectory);
        return XDocument.Load(found!).Descendants("data")
            .ToDictionary(d => (string)d.Attribute("name")!, d => d.Element("value")!.Value);
    }

    [Theory]
    [MemberData(nameof(StringTables.Files), MemberType = typeof(StringTables))]
    public void Fr17_every_sentence_exists_in_every_language_and_fits_two_lines(string file)
    {
        var strings = Strings(file);
        foreach (var key in StopReasonText.AllKeys)
        {
            Assert.True(strings.ContainsKey(key), $"{file} has no {key}");
            // Virtualization being off is the one sentence that also says what to change on
            // the computer, step by step, so it runs longer than two lines; the bar wraps it.
            Assert.InRange(strings[key].Length, 1, key == StopReasonText.Virtualization ? 1000 : 120);
            Assert.DoesNotContain("0x", strings[key]);
        }
        Assert.True(strings.ContainsKey("LastReasonDetails.Header"), $"{file} has no details header");
        Assert.True(strings.ContainsKey("LastReasonCopy.ToolTip"), $"{file} has no copy label");
    }

    [Theory]
    [InlineData("the guest did not start: Android's image did not pass verified boot, so it was not started: boot does not have the hash its vbmeta records")]
    // The reason after it names a disk that could not be read; that is still the verification's.
    [InlineData("the guest did not start: Android's image did not pass verified boot, so it was not started: cannot read the system disk: not enough space")]
    public async Task Fr36_a_boot_the_host_refused_to_verify_gets_its_own_sentence(string reason)
    {
        var vm = await General(reason);
        Assert.Equal(StopReasonText.NotVerified, vm.LastReason);
        Assert.Equal(reason, vm.LastReasonDetail);
    }

    [Fact]
    public void Fr17_korean_sentences_end_formally()
    {
        var strings = Strings("Strings.ko.resx");
        // The template for two causes ends with the second one, which ends formally itself.
        foreach (var key in StopReasonText.AllKeys.Concat(StopReasonText.VirtualizationKeys)
                     .Where(key => key != StopReasonText.VirtualizationTwo))
        {
            Assert.True(strings[key].EndsWith("니다.") || strings[key].EndsWith("십시오."), $"{key}: {strings[key]}");
        }
    }
}
