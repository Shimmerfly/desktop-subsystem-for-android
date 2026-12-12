namespace Dsa.Setup
{
    using System;

    /// <summary>
    /// Whether this setup must stop because the ARM64 package's programs cannot start here.
    ///
    /// The ARM64 package builds the settings app and the APK Installer as ARM64 .NET Framework
    /// programs, and only .NET Framework 4.8.1 has the ARM64 runtime they need. Windows 11 22H2
    /// and later have it; Windows 11 21H2 (build 22000) on ARM64 has only 4.8, where the two
    /// programs would install and then fail to start. So on an ARM64 PC without 4.8.1 the ARM64
    /// setup stops before it changes anything, says what is missing and where to get it, and
    /// installs nothing itself. The x64 package's programs run on 4.8, which every supported
    /// Windows has, so it never stops here.
    ///
    /// Plain C# with no registry access: the caller reads the one value and passes it in, so the
    /// tests run the same decision setup runs.
    /// </summary>
    internal static class NetFrameworkCheck
    {
        /// <summary>The key .NET Framework 4.5 and later record their version under, in the
        /// machine's native 64-bit view (an x64 program on ARM64 Windows shares that view).</summary>
        internal const string Key = @"SOFTWARE\Microsoft\NET Framework Setup\NDP\v4\Full";

        /// <summary>The DWORD value under <see cref="Key"/> that says which version is installed.</summary>
        internal const string ValueName = "Release";

        /// <summary>The lowest Release value of .NET Framework 4.8.1 (the one Windows 11 22H2 and
        /// later carry; every later version is higher).</summary>
        internal const int Release481 = 533320;

        /// <summary>Microsoft's download page for .NET Framework 4.8.1.</summary>
        internal const string DownloadUrl = "https://dotnet.microsoft.com/download/dotnet-framework/net481";

        /// <summary>IMAGE_FILE_MACHINE_ARM64, as the engine's NativeMachine variable gives it.</summary>
        internal const long MachineArm64 = 0xAA64;

        /// <summary>The package architecture the bundle names for its ARM64 package.</summary>
        internal const string PackageArm64 = "arm64";

        /// <summary>Whether the package needs .NET Framework 4.8.1 on this machine at all: only
        /// the ARM64 package on an ARM64 machine does. When false, nothing is read.</summary>
        internal static bool Applies(long? nativeMachine, string packageArchitecture) =>
            nativeMachine == MachineArm64
            && string.Equals(packageArchitecture, PackageArm64, StringComparison.OrdinalIgnoreCase);

        /// <summary>
        /// True when setup must stop: the ARM64 package on an ARM64 machine whose .NET Framework
        /// Release value is missing or lower than 4.8.1's. <paramref name="release"/> is the value
        /// read, or null when the key or the value is not there.
        /// </summary>
        internal static bool Stops(long? nativeMachine, string packageArchitecture, int? release) =>
            Applies(nativeMachine, packageArchitecture) && !(release >= Release481);

        /// <summary>The action setup was started for, when it is one this check does not stop:
        /// uninstalling (which must always work), the command line help, and copying the
        /// package to a folder (layout), none of which installs anything.</summary>
        internal static bool Exempt(string action) =>
            action == "Uninstall" || action == "Help" || action == "Layout";
    }
}
