using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Xml.Linq;
using Xunit;

namespace Dsa.Settings.Core.Tests;

/// <summary>The settings app and the APK Installer run on the .NET Framework in Windows. These
/// hold the parts that framework lacked and the apps now make themselves: the command line the
/// dsa command gets, waiting for a process and ending its tree, and the projects' shape.</summary>
public class Fr17NetFrameworkTests
{
    private static string Find(params string[] parts)
    {
        var inSettings = Path.Combine(parts);
        string[] relative = { inSettings, Path.Combine("host", "platform", "windows", "settings", inSettings) };
        for (var dir = new DirectoryInfo(AppContext.BaseDirectory); dir is not null; dir = dir.Parent)
        {
            var found = relative.Select(r => Path.Combine(dir.FullName, r)).FirstOrDefault(File.Exists);
            if (found is not null)
            {
                return found;
            }
        }
        throw new FileNotFoundException(inSettings);
    }

    [DllImport("shell32.dll", SetLastError = true)]
    private static extern IntPtr CommandLineToArgvW([MarshalAs(UnmanagedType.LPWStr)] string commandLine, out int count);

    [DllImport("kernel32.dll")]
    private static extern IntPtr LocalFree(IntPtr memory);

    /// <summary>What a child process gets back from <paramref name="arguments"/>, read by Windows'
    /// own parser after a program name.</summary>
    private static string[] AsChildReadsThem(string arguments)
    {
        var list = CommandLineToArgvW("dsa.exe " + arguments, out var count);
        if (list == IntPtr.Zero)
        {
            throw new Win32Exception();
        }
        try
        {
            return Enumerable.Range(1, count - 1)
                .Select(i => Marshal.PtrToStringUni(Marshal.ReadIntPtr(list, i * IntPtr.Size))!)
                .ToArray();
        }
        finally
        {
            LocalFree(list);
        }
    }

    public static IEnumerable<object[]> ArgumentLists() => new[]
    {
        new object[] { new[] { "status", "--json" } },
        new object[] { new[] { "apk", "install", @"C:\Users\me\Downloads\My Apps\notes.apk" } },
        new object[] { new[] { "backup", "create", @"D:\Backups\", "--to", @"C:\dir with space\" } },
        new object[] { new[] { "settings", "set", "name", "say \"hi\"" } },
        new object[] { new[] { "x", @"a\\b", @"a\""b", @"\\server\share\", "" } },
        new object[] { new[] { "tab\tin", "new\nline", "trailing\\\\", "\"", "\\" } },
        new object[] { new[] { "한국어 경로\\앱.apk", "--lang", "zh-TW" } },
    };

    [Theory]
    [MemberData(nameof(ArgumentLists))]
    public void Fr17_the_dsa_command_gets_every_argument_unchanged(string[] arguments)
    {
        Assert.Equal(arguments, AsChildReadsThem(CommandLine.Join(arguments)));
    }

    [Fact]
    public void Fr17_plain_arguments_are_not_quoted()
    {
        Assert.Equal("status --json", CommandLine.Join(new[] { "status", "--json" }));
        Assert.Equal("\"\" \"a b\" \"c\\\"d\"", CommandLine.Join(new[] { "", "a b", "c\"d" }));
        var start = new ProcessStartInfo("dsa.exe");
        start.SetArguments(new[] { "apk", "install", "a b.apk" });
        Assert.Equal("apk install \"a b.apk\"", start.Arguments);
    }

    [Fact]
    public void Fr17_string_members_behave_as_newer_dotnet_does()
    {
        Assert.True("Cannot reach the DSA service".Contains("reach the dsa", StringComparison.OrdinalIgnoreCase));
        Assert.False("Cannot reach".Contains("reach the", StringComparison.Ordinal));
        Assert.Equal("aabbcc", "aa:bb:cc".Replace(":", "", StringComparison.Ordinal));
        Assert.Equal("x-y-z", "xAByABz".Replace("ab", "-", StringComparison.OrdinalIgnoreCase));
        Assert.Equal("same", "same".Replace("none", "x", StringComparison.Ordinal));
        Assert.Equal(new[] { (1, "a"), (2, "b") }, new[] { 1, 2, 3 }.Zip(new[] { "a", "b" }).ToArray());
    }

    [Fact]
    public async Task Fr17_waiting_for_a_process_ends_when_it_exits()
    {
        using var process = Process.Start(new ProcessStartInfo(Path.Combine(Environment.SystemDirectory, "cmd.exe"), "/c exit 7")
        {
            UseShellExecute = false,
            CreateNoWindow = true,
        })!;
        await process.WaitForExitAsync().WaitAsync(TimeSpan.FromSeconds(30));
        Assert.True(process.HasExited);
        Assert.Equal(7, process.ExitCode);
        // A process that has already ended is waited for at once.
        await process.WaitForExitAsync().WaitAsync(TimeSpan.FromSeconds(5));
    }

    [Fact]
    public async Task Fr17_a_cancelled_wait_ends_without_the_process()
    {
        using var process = Process.Start(new ProcessStartInfo(Path.Combine(Environment.SystemDirectory, "cmd.exe"),
            "/c ping -n 60 127.0.0.1")
        {
            UseShellExecute = false,
            CreateNoWindow = true,
            RedirectStandardOutput = true,
        })!;
        try
        {
            using var cancel = new CancellationTokenSource();
            var wait = process.WaitForExitAsync(cancel.Token);
            var line = process.StandardOutput.ReadLineAsync(cancel.Token);
            cancel.Cancel();
            await Assert.ThrowsAnyAsync<OperationCanceledException>(() => wait);
            Assert.False(process.HasExited);
            var read = await Task.WhenAny(line, Task.Delay(TimeSpan.FromSeconds(30)));
            Assert.Same(line, read);
            Assert.True(line.IsCanceled || line.Status == TaskStatus.RanToCompletion);
        }
        finally
        {
            process.Kill(entireProcessTree: true);
        }
    }

    [Fact]
    public async Task Fr17_ending_a_process_tree_ends_the_processes_it_started()
    {
        using var process = Process.Start(new ProcessStartInfo(Path.Combine(Environment.SystemDirectory, "cmd.exe"),
            "/c ping -n 60 127.0.0.1 >nul")
        {
            UseShellExecute = false,
            CreateNoWindow = true,
        })!;
        // cmd starts ping a moment after it starts itself.
        List<Process> children = new();
        for (var tries = 0; tries < 100 && children.Count == 0; tries++)
        {
            children = ProcessTree.Descendants(process);
            if (children.Count == 0)
            {
                await Task.Delay(100);
            }
        }
        Assert.NotEmpty(children);

        process.Kill(entireProcessTree: true);

        await process.WaitForExitAsync().WaitAsync(TimeSpan.FromSeconds(30));
        foreach (var child in children)
        {
            using (child)
            {
                await child.WaitForExitAsync().WaitAsync(TimeSpan.FromSeconds(30));
                Assert.True(child.HasExited);
            }
        }
    }

    [Fact]
    public void Fr17_the_machine_processor_is_the_machines_even_in_an_emulated_process()
    {
        Assert.Equal(Architecture.Arm64, MachineArchitecture.FromMachine(0xAA64));
        Assert.Equal(Architecture.X64, MachineArchitecture.FromMachine(0x8664));
        Assert.Equal(Architecture.X86, MachineArchitecture.FromMachine(0x014c));
        Assert.Null(MachineArchitecture.FromMachine(0));
        // The machine's own processor, as Windows keeps it for every process. The tests run in
        // an x64 process, which an ARM64 runner emulates; the answer is still ARM64 there.
        using var environment = Microsoft.Win32.RegistryKey.OpenBaseKey(Microsoft.Win32.RegistryHive.LocalMachine,
                Microsoft.Win32.RegistryView.Registry64)
            .OpenSubKey(@"SYSTEM\CurrentControlSet\Control\Session Manager\Environment")!;
        var expected = (string?)environment.GetValue("PROCESSOR_ARCHITECTURE") switch
        {
            "ARM64" => Architecture.Arm64,
            "AMD64" => Architecture.X64,
            var other => throw new InvalidOperationException("this machine's processor is " + other),
        };
        Assert.Equal(expected, MachineArchitecture.Native());
        Assert.Equal(expected == Architecture.Arm64 ? new[] { "arm64-v8a" } : new[] { "x86_64", "x86" },
            ApkInstallViewModel.HostAbis());
    }

    [Theory]
    [InlineData("DsaSettings", "DsaSettings.csproj")]
    [InlineData("DsaApkInstaller", "DsaApkInstaller.csproj")]
    public void Fr17_each_app_is_one_executable_for_the_framework_in_windows(string folder, string file)
    {
        var project = XDocument.Load(Find(folder, file));
        string? Property(string name) => (string?)project.Descendants(name).SingleOrDefault();
        Assert.Equal("net48", Property("TargetFramework"));
        Assert.Null(Property("SelfContained"));
        Assert.Null(Property("RuntimeIdentifier"));
        Assert.Null(Property("PublishReadyToRun"));
        Assert.Empty(project.Descendants("RuntimeHostConfigurationOption"));
        // Never the AnyCPU that runs as emulated x64 on ARM64 Windows: x64, or ARM64 for an
        // ARM64 package.
        var targets = project.Descendants("PlatformTarget").ToList();
        Assert.Equal(new[] { "ARM64", "x64" }, targets.Select(t => t.Value).OrderBy(v => v, StringComparer.Ordinal));
        Assert.Contains(targets, t => (string?)t.Attribute("Condition") == "'$(Platform)' == 'ARM64'" && t.Value == "ARM64");
        // The libraries are merged into the executable when it is built.
        Assert.Equal(@"$(MSBuildThisFileDirectory)..\MergeIntoExe.targets", Property("ILRepackTargetsFile"));
        Assert.Contains(project.Descendants("PackageReference"), r => (string?)r.Attribute("Include") == "ILRepack.Lib.MSBuild.Task");
        Assert.Contains(project.Descendants("ProjectReference"), r => (string?)r.Attribute("Include") == @"..\WpfUi\Wpf.Ui.csproj");
        Assert.DoesNotContain(project.Descendants("PackageReference"), r => (string?)r.Attribute("Include") == "WPF-UI");

        var config = XDocument.Load(Find(folder, "App.config"));
        Assert.Equal(".NETFramework,Version=v4.8",
            (string?)config.Descendants("supportedRuntime").Single().Attribute("sku"));
    }

    [Fact]
    public void Fr17_the_merge_takes_every_library_and_leaves_none_beside_the_executable()
    {
        var targets = XDocument.Load(Find("MergeIntoExe.targets"));
        var merge = targets.Descendants("Target").Single(t => (string?)t.Attribute("Name") == "MergeIntoExe");
        Assert.Equal("CopyFilesToOutputDirectory", (string?)merge.Attribute("AfterTargets"));
        var repack = merge.Element("ILRepack")!;
        Assert.Equal("$(OutDir)$(TargetFileName)", (string?)repack.Attribute("OutputFile"));
        Assert.Equal("@(_MergeInput)", (string?)repack.Attribute("InputAssemblies"));
        Assert.Contains("@(_MergeLibrary->'$(OutDir)%(Filename)%(Extension)')",
            (string?)merge.Element("Delete")!.Attribute("Files"));
    }

    [Fact]
    public void Fr17_wpf_ui_is_built_from_its_pinned_source_with_the_merged_theme_lookup()
    {
        var script = File.ReadAllText(Find("WpfUi", "fetch-wpf-ui.ps1"));
        Assert.Contains("$version = '3.0.5'", script);
        Assert.Matches(@"\$sha256 = '[0-9a-f]{64}'", script);
        Assert.Contains("internal const string LibraryNamespace = \"wpf.ui\";", script);
        var project = XDocument.Load(Find("WpfUi", "Wpf.Ui.csproj"));
        Assert.Equal("Wpf.Ui", (string?)project.Descendants("AssemblyName").Single());
        Assert.Equal("net48", (string?)project.Descendants("TargetFramework").Single());
    }
}
