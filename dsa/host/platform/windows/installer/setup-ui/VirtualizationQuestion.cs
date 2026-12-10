namespace Dsa.Setup
{
    using System;
    using System.Runtime.InteropServices;

    /// <summary>
    /// The question setup asks when virtualization is off, as a Windows task dialog with three
    /// labelled buttons: [Turn on and install] (the default), [Install without turning on] and
    /// [Cancel setup]. A message box can only say Yes and No, and No read as "cancel setup" to
    /// users while it meant "install without turning on". The task dialog is the one Windows
    /// draws for its own questions, so a screen reader, the keyboard (Tab, the arrow keys, Enter,
    /// Escape) and high contrast work as in Windows itself. comctl32 version 6, which has it, is
    /// named in app.manifest.
    /// </summary>
    internal static class VirtualizationQuestion
    {
        private const int TurnOnId = 100;
        private const int InstallWithoutId = 101;
        private const int CancelSetupId = 102;
        private const int IdCancel = 2;

        private const int TdfAllowDialogCancellation = 0x0008;
        private const int TdfPositionRelativeToWindow = 0x1000;

        /// <summary>TD_INFORMATION_ICON, MAKEINTRESOURCE(-3).</summary>
        private static readonly IntPtr InformationIcon = new IntPtr(0xFFFD);

        /// <summary>Asks, modal to the setup window, and returns the answer. Escape and the
        /// dialog's close button answer <see cref="VirtualizationChoice.CancelSetup"/>. If
        /// Windows cannot show the dialog, setup goes on as the Install button asked, the way an
        /// unattended installation does: it installs and leaves virtualization as it is, which
        /// the settings app then offers to turn on.</summary>
        public static VirtualizationChoice Ask(IntPtr owner, string question, Action<string> log)
        {
            var labels = new[]
            {
                Text.VirtualizationTurnOnButton,
                Text.VirtualizationInstallWithoutButton,
                Text.VirtualizationCancelSetupButton,
            };
            var ids = new[] { TurnOnId, InstallWithoutId, CancelSetupId };
            int buttonSize = Marshal.SizeOf(typeof(TaskDialogButton));
            var strings = new IntPtr[labels.Length];
            IntPtr buttons = Marshal.AllocHGlobal(buttonSize * labels.Length);
            try
            {
                for (int i = 0; i < labels.Length; i++)
                {
                    strings[i] = Marshal.StringToHGlobalUni(labels[i]);
                    Marshal.StructureToPtr(new TaskDialogButton { Id = ids[i], Text = strings[i] },
                        IntPtr.Add(buttons, i * buttonSize), false);
                }

                var config = new TaskDialogConfig
                {
                    Size = (uint)Marshal.SizeOf(typeof(TaskDialogConfig)),
                    Parent = owner,
                    Flags = TdfAllowDialogCancellation | TdfPositionRelativeToWindow,
                    WindowTitle = Text.Caption,
                    MainIcon = InformationIcon,
                    Content = question,
                    ButtonCount = (uint)labels.Length,
                    Buttons = buttons,
                    DefaultButton = TurnOnId,
                };
                int hresult;
                int pressed;
                try
                {
                    hresult = TaskDialogIndirect(ref config, out pressed, IntPtr.Zero, IntPtr.Zero);
                }
                catch (EntryPointNotFoundException e)
                {
                    // Only comctl32 version 5 was loaded: the manifest was not applied.
                    log("could not show the virtualization question: " + e.Message + "; installing without turning it on");
                    return VirtualizationChoice.InstallWithoutTurningOn;
                }

                if (hresult < 0)
                {
                    log("could not show the virtualization question (HRESULT 0x" + hresult.ToString("X8") +
                        "); installing without turning it on");
                    return VirtualizationChoice.InstallWithoutTurningOn;
                }

                switch (pressed)
                {
                    case TurnOnId:
                        return VirtualizationChoice.TurnOnAndInstall;
                    case InstallWithoutId:
                        return VirtualizationChoice.InstallWithoutTurningOn;
                    case CancelSetupId:
                    case IdCancel:
                    default:
                        return VirtualizationChoice.CancelSetup;
                }
            }
            finally
            {
                foreach (var text in strings)
                {
                    if (text != IntPtr.Zero)
                    {
                        Marshal.FreeHGlobal(text);
                    }
                }

                Marshal.FreeHGlobal(buttons);
            }
        }

        // TASKDIALOGCONFIG and TASKDIALOG_BUTTON are packed to one byte in commctrl.h.
        [StructLayout(LayoutKind.Sequential, Pack = 1)]
        private struct TaskDialogButton
        {
            public int Id;
            public IntPtr Text;
        }

        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode, Pack = 1)]
        private struct TaskDialogConfig
        {
            public uint Size;
            public IntPtr Parent;
            public IntPtr Instance;
            public int Flags;
            public int CommonButtons;
            [MarshalAs(UnmanagedType.LPWStr)] public string WindowTitle;
            public IntPtr MainIcon;
            [MarshalAs(UnmanagedType.LPWStr)] public string MainInstruction;
            [MarshalAs(UnmanagedType.LPWStr)] public string Content;
            public uint ButtonCount;
            public IntPtr Buttons;
            public int DefaultButton;
            public uint RadioButtonCount;
            public IntPtr RadioButtons;
            public int DefaultRadioButton;
            [MarshalAs(UnmanagedType.LPWStr)] public string VerificationText;
            [MarshalAs(UnmanagedType.LPWStr)] public string ExpandedInformation;
            [MarshalAs(UnmanagedType.LPWStr)] public string ExpandedControlText;
            [MarshalAs(UnmanagedType.LPWStr)] public string CollapsedControlText;
            public IntPtr FooterIcon;
            [MarshalAs(UnmanagedType.LPWStr)] public string Footer;
            public IntPtr Callback;
            public IntPtr CallbackData;
            public uint Width;
        }

        [DllImport("comctl32.dll", CharSet = CharSet.Unicode, ExactSpelling = true)]
        private static extern int TaskDialogIndirect(ref TaskDialogConfig config, out int button,
            IntPtr radioButton, IntPtr verificationChecked);
    }
}
