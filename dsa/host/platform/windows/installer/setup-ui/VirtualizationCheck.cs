namespace Dsa.Setup
{
    using System;
    using System.IO;
    using System.Management;
    using Microsoft.Win32;

    /// <summary>Reads the computer's virtualization before installing, the way the service reads
    /// it after a refused start, as far as setup can without administrator rights. Nothing here
    /// changes anything; a value that cannot be read is left null and logged.</summary>
    internal static class VirtualizationCheck
    {
        /// <summary>The boot entry the running Windows started from (<c>{current}</c>).</summary>
        private const string CurrentBootEntry = "{fa926493-6f1c-4193-a414-58f0b2456d1e}";

        /// <summary>The boot entry's hypervisorlaunchtype (BcdOSLoaderInteger_HypervisorLaunchType).</summary>
        private const uint HypervisorLaunchTypeElement = 0x250000f0;

        /// <summary>Win32_OptionalFeature.InstallState for a feature that is on, off, or not on
        /// the computer.</summary>
        private const uint Enabled = 1;
        private const uint Disabled = 2;
        private const uint Absent = 3;

        public static VirtualizationReading Read(Action<string> log)
        {
            var reading = new VirtualizationReading
            {
                HypervisorRunning = Attempt(log, "hypervisor running", HypervisorRunning),
                FeatureOn = Attempt(log, "hypervisor feature", FeatureOn),
                RestartPending = Attempt(log, "restart pending", RestartPending) ?? false,
            };
            // A running hypervisor hides the processor's virtualization, which then reads off.
            if (reading.HypervisorRunning == false)
            {
                reading.FirmwareOn = Attempt(log, "firmware virtualization", FirmwareOn);
            }
            reading.LaunchOff = Attempt(log, "boot configuration", LaunchOff);
            log("virtualization before installing: " + reading);
            return reading;
        }

        private static bool? Attempt(Action<string> log, string what, Func<bool?> read)
        {
            try
            {
                return read();
            }
            catch (Exception e)
            {
                log("virtualization before installing: " + what + " not read: " + e.Message);
                return null;
            }
        }

        private static bool? HypervisorRunning()
        {
            using (var searcher = new ManagementObjectSearcher(@"root\cimv2", "SELECT HypervisorPresent FROM Win32_ComputerSystem"))
            {
                foreach (ManagementBaseObject row in searcher.Get())
                {
                    using (row)
                    {
                        return row["HypervisorPresent"] as bool?;
                    }
                }
            }
            return null;
        }

        private static bool? FirmwareOn()
        {
            using (var searcher = new ManagementObjectSearcher(@"root\cimv2", "SELECT VirtualizationFirmwareEnabled FROM Win32_Processor"))
            {
                foreach (ManagementBaseObject row in searcher.Get())
                {
                    using (row)
                    {
                        return row["VirtualizationFirmwareEnabled"] as bool?;
                    }
                }
            }
            return null;
        }

        /// <summary>The service's rule: either feature on means the feature is not the cause;
        /// Virtual Machine Platform off or absent means it is. Without an answer from WMI,
        /// vmcompute.exe, which both bring, tells it.</summary>
        private static bool? FeatureOn()
        {
            try
            {
                bool? found = null;
                using (var searcher = new ManagementObjectSearcher(@"root\cimv2",
                    "SELECT Name, InstallState FROM Win32_OptionalFeature WHERE Name = 'VirtualMachinePlatform' OR Name = 'Microsoft-Hyper-V-Hypervisor'"))
                {
                    foreach (ManagementBaseObject row in searcher.Get())
                    {
                        using (row)
                        {
                            var state = Convert.ToUInt32(row["InstallState"]);
                            var name = row["Name"] as string;
                            if (state == Enabled)
                            {
                                return true;
                            }
                            if (string.Equals(name, "VirtualMachinePlatform", StringComparison.OrdinalIgnoreCase)
                                && (state == Disabled || state == Absent))
                            {
                                found = false;
                            }
                        }
                    }
                }
                if (found != null)
                {
                    return found;
                }
            }
            catch (ManagementException)
            {
                // Read the file below instead.
            }
            return File.Exists(Path.Combine(Environment.SystemDirectory, "vmcompute.exe"));
        }

        private static bool? RestartPending()
        {
            using (var key = Registry.LocalMachine.OpenSubKey(
                @"SOFTWARE\Microsoft\Windows\CurrentVersion\Component Based Servicing\RebootPending"))
            {
                return key != null;
            }
        }

        /// <summary>The running boot entry's hypervisorlaunchtype, through the BCD WMI provider
        /// with the backup privilege. It needs administrator rights, so without them WMI refuses
        /// and the value stays unread.</summary>
        private static bool? LaunchOff()
        {
            var scope = new ManagementScope(@"\\.\root\WMI", new ConnectionOptions
            {
                Impersonation = ImpersonationLevel.Impersonate,
                EnablePrivileges = true,
            });
            scope.Connect();
            using (var storeClass = new ManagementClass(scope, new ManagementPath("BcdStore"), null))
            {
                var open = storeClass.GetMethodParameters("OpenStore");
                open["File"] = string.Empty;
                var opened = storeClass.InvokeMethod("OpenStore", open, null);
                if (!(opened["ReturnValue"] is bool storeOpened) || !storeOpened)
                {
                    return null;
                }
                var store = (ManagementBaseObject)opened["Store"];
                using (var storeObject = new ManagementObject(scope, new ManagementPath((string)store["__RELPATH"]), null))
                {
                    var openEntry = storeObject.GetMethodParameters("OpenObject");
                    openEntry["Id"] = CurrentBootEntry;
                    var entryOpened = storeObject.InvokeMethod("OpenObject", openEntry, null);
                    if (!(entryOpened["ReturnValue"] is bool entryFound) || !entryFound)
                    {
                        return null;
                    }
                    var entry = (ManagementBaseObject)entryOpened["Object"];
                    using (var entryObject = new ManagementObject(scope, new ManagementPath((string)entry["__RELPATH"]), null))
                    {
                        var get = entryObject.GetMethodParameters("GetElement");
                        get["Type"] = HypervisorLaunchTypeElement;
                        var element = entryObject.InvokeMethod("GetElement", get, null);
                        // The provider answers false for an element the entry does not set, and
                        // the hypervisor then starts.
                        if (!(element["ReturnValue"] is bool hasElement) || !hasElement)
                        {
                            return false;
                        }
                        var value = (ManagementBaseObject)element["Element"];
                        return Convert.ToUInt64(value["Integer"]) == 0;
                    }
                }
            }
        }
    }
}
