using System.Runtime.InteropServices;

namespace Dsa.Settings.Core;

/// <summary>The processor of the machine itself, not of the process. .NET Framework reports
/// the process's view in RuntimeInformation.OSArchitecture, which is X64 for a process that
/// Windows on ARM64 runs emulated; IsWow64Process2 tells the machine's own.</summary>
public static class MachineArchitecture
{
    private const ushort ImageFileMachineI386 = 0x014c;
    private const ushort ImageFileMachineAmd64 = 0x8664;
    private const ushort ImageFileMachineArm64 = 0xAA64;

    /// <summary>The machine's processor: from IsWow64Process2 where Windows has it (Windows 10
    /// 1709 and later), else as the runtime reports it.</summary>
    public static Architecture Native()
    {
        try
        {
            if (IsWow64Process2(GetCurrentProcess(), out _, out var machine))
            {
                return FromMachine(machine) ?? RuntimeInformation.OSArchitecture;
            }
        }
        catch (EntryPointNotFoundException)
        {
        }
        return RuntimeInformation.OSArchitecture;
    }

    /// <summary>The architecture of a PE machine type (IMAGE_FILE_MACHINE_*), or null for one
    /// these apps do not run on.</summary>
    public static Architecture? FromMachine(ushort machine) => machine switch
    {
        ImageFileMachineArm64 => Architecture.Arm64,
        ImageFileMachineAmd64 => Architecture.X64,
        ImageFileMachineI386 => Architecture.X86,
        _ => null,
    };

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool IsWow64Process2(IntPtr process, out ushort processMachine, out ushort nativeMachine);

    [DllImport("kernel32.dll")]
    private static extern IntPtr GetCurrentProcess();
}
