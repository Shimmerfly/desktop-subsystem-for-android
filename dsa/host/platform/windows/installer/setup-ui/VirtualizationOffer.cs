#nullable enable
using System.Collections.Generic;
using System.Linq;

namespace Dsa.Setup
{
    /// <summary>What setup read of the computer's virtualization before installing, without
    /// administrator rights. A value it could not read is null.</summary>
    internal sealed class VirtualizationReading
    {
        /// <summary>Whether a feature that brings the hypervisor (Virtual Machine Platform, or
        /// Hyper-V's hypervisor) is on.</summary>
        public bool? FeatureOn { get; set; }

        /// <summary>Whether the boot entry Windows started from sets hypervisorlaunchtype Off.
        /// Reading it needs administrator rights, so it is usually null.</summary>
        public bool? LaunchOff { get; set; }

        /// <summary>Whether a hypervisor runs now.</summary>
        public bool? HypervisorRunning { get; set; }

        /// <summary>Whether the firmware turned the processor's virtualization on (meaningful only
        /// while no hypervisor runs).</summary>
        public bool? FirmwareOn { get; set; }

        /// <summary>Whether Windows waits for a restart to finish changing its features.</summary>
        public bool RestartPending { get; set; }

        public override string ToString() =>
            $"feature on {Show(FeatureOn)}, hypervisorlaunchtype Off {Show(LaunchOff)}, hypervisor running {Show(HypervisorRunning)}, " +
            $"firmware virtualization on {Show(FirmwareOn)}, restart pending {(RestartPending ? "yes" : "no")}";

        private static string Show(bool? value) => value is null ? "not read" : value.Value ? "yes" : "no";
    }

    /// <summary>The three answers to the question setup asks when virtualization is off.</summary>
    internal enum VirtualizationChoice
    {
        /// <summary>Turn on what is listed and install DSA (the default button).</summary>
        TurnOnAndInstall,

        /// <summary>Install DSA and leave virtualization as it is.</summary>
        InstallWithoutTurningOn,

        /// <summary>Install nothing and change nothing: setup ends as cancelled. Escape and the
        /// question's close button answer this too.</summary>
        CancelSetup,
    }

    /// <summary>Whether setup offers to turn virtualization on, and what it passes to the package
    /// (<c>DSA_ENABLE_VIRTUALIZATION</c>). The package's action, run as the system, reads the
    /// computer again and turns on only the causes named that read as off then.</summary>
    internal static class VirtualizationOffer
    {
        /// <summary>The bundle variable and the package property.</summary>
        public const string Variable = "DSA_ENABLE_VIRTUALIZATION";

        /// <summary>Its value when nothing is to be changed.</summary>
        public const string No = "0";

        /// <summary>The causes, by the names the service and the helper use.</summary>
        public const string FeatureCause = "vm_platform_feature_off";
        public const string LaunchCause = "hypervisor_launch_off";

        /// <summary>Whether the boot configuration is the likely cause although setup could not
        /// read it: no hypervisor runs, the feature is on, the firmware is not read as off, and
        /// no restart is pending that would explain it. Setup then says it will check, and the
        /// package's action changes it only if it reads Off.</summary>
        public static bool LaunchSuspected(VirtualizationReading reading) =>
            reading.LaunchOff is null && reading.HypervisorRunning == false && reading.FeatureOn == true
            && reading.FirmwareOn != false && !reading.RestartPending;

        /// <summary>The causes setup offers to turn on, in the order they are fixed: the feature
        /// when it reads off, then the boot configuration when it reads Off or is suspected.</summary>
        public static IReadOnlyList<string> Causes(VirtualizationReading reading)
        {
            var causes = new List<string>();
            if (reading.FeatureOn == false)
            {
                causes.Add(FeatureCause);
            }
            if (reading.LaunchOff == true || LaunchSuspected(reading))
            {
                causes.Add(LaunchCause);
            }
            return causes;
        }

        /// <summary>Whether a value of the variable asks for a change: set, and not "0".</summary>
        public static bool IsYes(string? value) => !string.IsNullOrWhiteSpace(value) && value!.Trim() != No;

        /// <summary>The value passed to the package. A value given on the command line wins
        /// (<c>DSA_ENABLE_VIRTUALIZATION=1</c>). Otherwise only a user who saw the question and
        /// said yes turns anything on, and then only the causes offered; a quiet or passive
        /// installation, which asks nothing, changes nothing.</summary>
        public static string PropertyValue(bool interactive, string? commandLine, IReadOnlyList<string> offered, bool agreed)
        {
            if (IsYes(commandLine))
            {
                return commandLine!.Trim();
            }
            if (!interactive || !agreed || offered.Count == 0)
            {
                return No;
            }
            return string.Join(",", offered);
        }

        /// <summary>Whether the answer lets setup go on to install. Cancelling installs nothing.</summary>
        public static bool Installs(VirtualizationChoice choice) => choice != VirtualizationChoice.CancelSetup;

        /// <summary>Whether the answer turns on what was offered.</summary>
        public static bool Agreed(VirtualizationChoice choice) => choice == VirtualizationChoice.TurnOnAndInstall;

        /// <summary>The answer as the log names it.</summary>
        public static string Describe(VirtualizationChoice choice) =>
            choice == VirtualizationChoice.TurnOnAndInstall ? "turn on and install"
            : choice == VirtualizationChoice.InstallWithoutTurningOn ? "install without turning on"
            : "cancel setup";

        /// <summary>The question: what was found, one line each, then whether to turn it on.</summary>
        public static string Question(VirtualizationReading reading, IReadOnlyList<string> offered)
        {
            var lines = new List<string> { Text.VirtualizationIntro };
            if (offered.Contains(FeatureCause))
            {
                lines.Add("• " + Text.VirtualizationFeatureOff);
            }
            if (offered.Contains(LaunchCause))
            {
                lines.Add("• " + (reading.LaunchOff == true ? Text.VirtualizationLaunchOff : Text.VirtualizationLaunchUnread));
            }
            lines.Add(string.Empty);
            lines.Add(Text.VirtualizationAsk);
            return string.Join("\n", lines);
        }
    }
}
