using System.Globalization;
using System.Text.RegularExpressions;

namespace Dsa.Settings.Core;

/// <summary>Turns the service's account of why Android stopped into the key of a short sentence
/// for the user. The account is written for logs and can hold a whole HCS document, so it is
/// shown only when the user asks for the details.</summary>
public static partial class StopReasonText
{
    public const string Requested = "LastReason_Requested";
    public const string Updating = "LastReason_Updating";
    public const string Virtualization = "LastReason_Virtualization";
    public const string InvalidConfiguration = "LastReason_InvalidConfiguration";
    public const string OutOfMemory = "LastReason_OutOfMemory";
    public const string Disk = "LastReason_Disk";
    public const string TimedOut = "LastReason_TimedOut";
    public const string Lost = "LastReason_Lost";
    public const string General = "LastReason_General";
    public const string Host = "LastReason_Host";
    /// <summary>The host refused to boot Android's image because it did not pass verified boot: it is
    /// not DSA's, or it was changed.</summary>
    public const string NotVerified = "LastReason_NotVerified";

    /// <summary>What the service's account of a start the host refused starts with. The image
    /// is not to blame for it and is kept.</summary>
    public const string HostPrefix = "this computer could not run Android (a problem with the host, not with Android's image): ";

    /// <summary>Every sentence a reason can map to.</summary>
    public static readonly IReadOnlyList<string> AllKeys = new[]
    {
        Requested, Updating, Virtualization, InvalidConfiguration, OutOfMemory, Disk, TimedOut, Lost, General, Host, NotVerified,
    };

    /// <summary>Virtualization is off, with the one cause the service found ({0}).</summary>
    public const string VirtualizationOne = "LastReason_VirtualizationOne";
    /// <summary>Virtualization is off, with the two causes the service found ({0}, {1}).</summary>
    public const string VirtualizationTwo = "LastReason_VirtualizationTwo";
    /// <summary>The firmware's virtualization is off, and how to turn it on.</summary>
    public const string VirtualizationFirmware = "LastReason_VirtualizationFirmware";
    /// <summary>The Windows feature Virtual Machine Platform is off, and how to turn it on.</summary>
    public const string VirtualizationFeature = "LastReason_VirtualizationFeature";
    /// <summary>The boot configuration keeps the hypervisor from starting, and the command that
    /// lets it start.</summary>
    public const string VirtualizationLaunchOff = "LastReason_VirtualizationLaunchOff";

    /// <summary>The sentences that name only the causes of virtualization being off the
    /// service found.</summary>
    public static readonly IReadOnlyList<string> VirtualizationKeys = new[]
    {
        VirtualizationOne, VirtualizationTwo, VirtualizationFirmware, VirtualizationFeature, VirtualizationLaunchOff,
    };

    /// <summary>What the bar says when virtualization is off: only the causes the service found
    /// (<c>virtualization_causes</c> in <c>dsa status --json</c>, decided by the service), or
    /// the three causes when it names all three, none, or one this app does not know.</summary>
    public static string VirtualizationText(ITextSource text, IReadOnlyList<string>? causes)
    {
        var keys = (causes ?? Array.Empty<string>()).Select(CauseKey).ToList();
        if (keys.Count is 0 or >= 3 || keys.Any(key => key is null))
        {
            return text.Get(Virtualization);
        }
        return keys.Count == 1
            ? string.Format(CultureInfo.InvariantCulture, text.Get(VirtualizationOne), text.Get(keys[0]!))
            : string.Format(CultureInfo.InvariantCulture, text.Get(VirtualizationTwo), text.Get(keys[0]!), text.Get(keys[1]!));
    }

    /// <summary>The sentence of a cause the service names.</summary>
    private static string? CauseKey(string cause) => cause switch
    {
        "firmware_virtualization_off" => VirtualizationFirmware,
        "vm_platform_feature_off" => VirtualizationFeature,
        "hypervisor_launch_off" => VirtualizationLaunchOff,
        _ => null,
    };

    // Single phrases only. The HCS document names "Memory" and "Disk" as settings, so those
    // words alone say nothing about what failed.
    private static readonly (string Phrase, string Key)[] Phrases =
    {
        // First: the reason after it is the verification's, whose words may match another phrase.
        ("android's image did not pass verified boot", NotVerified),
        ("host compute system is not available", Virtualization),
        ("virtual machine platform", Virtualization),
        // HCS's own words when no hypervisor runs, and the service's account of finding that
        // at its start, before any start of Android.
        ("hyper-v is not installed", Virtualization),
        ("the hypervisor is not running on this computer", Virtualization),
        ("out of memory", OutOfMemory),
        ("not enough memory", OutOfMemory),
        ("cannot allocate memory", OutOfMemory),
        ("no space left on device", Disk),
        ("not enough space", Disk),
        ("the agent did not connect", TimedOut),
        ("the control channel was lost", Lost),
        ("android was stopped so that it does not keep failing", Lost),
    };

    private static readonly Regex CodePattern = new(@"\b0x([0-9a-fA-F]{8})\b");
    private static Regex Code() => CodePattern;

    /// <summary>The sentence's key for <paramref name="reason"/>. The error code counts only on
    /// the first line: the lines below it are the guest's console, whose hex numbers are
    /// addresses.</summary>
    public static string KeyFor(string reason)
    {
        if (reason == "stopped on request")
        {
            return Requested;
        }
        if (reason.StartsWith("DSA ", StringComparison.Ordinal) && reason.Contains("is being installed", StringComparison.Ordinal))
        {
            return Updating;
        }
        var firstLine = reason.Split(new[] { '\n' }, 2)[0];
        foreach (Match match in Code().Matches(firstLine))
        {
            var key = KeyForCode(uint.Parse(match.Groups[1].Value, NumberStyles.HexNumber, CultureInfo.InvariantCulture));
            if (key is not null)
            {
                return key;
            }
        }
        foreach (var (phrase, key) in Phrases)
        {
            if (reason.Contains(phrase, StringComparison.OrdinalIgnoreCase))
            {
                return key;
            }
        }
        return firstLine.StartsWith(HostPrefix, StringComparison.Ordinal) ? Host : General;
    }

    private static string? KeyForCode(uint code) => code switch
    {
        0x80370102 or 0xC0351000 => Virtualization, // Hyper-V not installed, no hypervisor present
        0x80070057 or 0x8037010D => InvalidConfiguration, // invalid argument, invalid JSON
        0x8007000E or 0x80070008 or 0x800705AA or 0x800705AF => OutOfMemory,
        0x80070070 or 0x80070027 or 0x80070017 or 0x8007045D => Disk, // disk full, CRC, I/O error
        _ => null,
    };
}
