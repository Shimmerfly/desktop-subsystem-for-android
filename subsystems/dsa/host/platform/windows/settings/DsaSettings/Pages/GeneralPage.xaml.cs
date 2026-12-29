using System.Windows;
using System.Windows.Controls;
using Dsa.Settings.Core;

namespace Dsa.Settings.Pages;

public partial class GeneralPage : Page
{
    private static GeneralViewModel ViewModel => App.General;

    public GeneralPage()
    {
        InitializeComponent();
        DataContext = ViewModel;
        StartAtSignInCard.DataContext = App.Settings;
        // The status as the watch says it, at each change; nothing is asked on a timer.
        StatusFollow.Attach(this, StatusFollow.Once(ViewModel.FollowAsync));
        Loaded += async (_, _) =>
        {
            await ViewModel.RefreshAsync();
            await App.Settings.LoadAsync();
        };
    }

    /// <summary>Starts a stopped Android, or restarts a running one once the user agrees that
    /// its app windows close.</summary>
    private async void OnStart(object sender, RoutedEventArgs e)
    {
        if (ViewModel.StartConfirms && !await Shell.Confirm(App.Text.Get("AndroidRestartConfirm.Title"),
                App.Text.Get("RestartConfirm.Body"), App.Text.Get("RestartButton.Content")))
        {
            return;
        }
        await ViewModel.PressStartAsync();
    }

    private async void OnStop(object sender, RoutedEventArgs e) => await ViewModel.StopAsync();

    // Only a click sends a change; the switch shows what the service keeps once it answers.
    private async void OnStartAtSignInToggled(object sender, RoutedEventArgs e) =>
        await App.Settings.SetStartAtSignInAsync(StartAtSignInSwitch.IsChecked == true);

    /// <summary>[Fix and restart]: the view model shows what changes, runs the change through
    /// Windows' administrator prompt, and asks whether to restart.</summary>
    private async void OnFixVirtualization(object sender, RoutedEventArgs e) =>
        await ViewModel.FixVirtualizationAsync(new VirtualizationFixUi());

    /// <summary>[Fix and restart]'s dialogs, administrator prompt and restart.</summary>
    private sealed class VirtualizationFixUi : IVirtualizationFixUi
    {
        public Task<bool> ConfirmAsync(string title, string text, string action) => Shell.Confirm(title, text, action);

        public Task<ElevatedRun> RunElevatedAsync(IReadOnlyList<string> args) => Shell.RunDsaElevatedForExitCode(args);

        public Task TellAsync(string title, string text) => Shell.Tell(title, text);

        public Task<bool> AskRestartAsync(string title, string text, string now, string later) =>
            Shell.Ask(title, text, now, later);

        public string? RestartComputer() => Shell.RestartComputer();
    }

    /// <summary>Copies what the service reported. The clipboard can be held by another program,
    /// and then nothing is copied.</summary>
    private void OnCopyLastReason(object sender, RoutedEventArgs e)
    {
        try
        {
            System.Windows.Clipboard.SetDataObject(ViewModel.LastReasonDetail, copy: true);
        }
        catch (System.Runtime.InteropServices.ExternalException)
        {
            return;
        }
        if (sender is UIElement button)
        {
            // Nothing on screen changes; a screen reader says the copy happened.
            Announce.Say(button, App.Text.Get("A11y_Copied"));
        }
    }

    private async void OnFreeze(object sender, RoutedEventArgs e) => await ViewModel.FreezeAsync();

    private async void OnRefresh(object sender, RoutedEventArgs e) => await ViewModel.RefreshAsync();

    private async void OnFirstSetup(object sender, RoutedEventArgs e)
    {
        if (Window.GetWindow(this) is { } window)
        {
            await GuideWindow.OpenAsync(window);
        }
    }

    private void OnOpenLogs(object sender, RoutedEventArgs e) => Shell.OpenFolder(Shell.UserLogFolder);

    private void OnOpenServiceLogs(object sender, RoutedEventArgs e) =>
        Shell.OpenFolder(Shell.ServiceLogFolder(App.Settings.LogDir));
}
