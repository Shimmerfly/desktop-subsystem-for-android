using System.Windows;
using System.Windows.Controls;
using Dsa.Settings.Core;

namespace Dsa.Settings.Pages;

public partial class MemoryPage : Page
{
    private static MemoryViewModel ViewModel => App.Memory;

    public MemoryPage()
    {
        InitializeComponent();
        DataContext = ViewModel;
        LimitSection.DataContext = App.Settings;
        // The numbers are live: one `dsa memory --watch` process runs while the page is seen,
        // reads the report once a second over one connection and says it when it changed, and
        // ends the moment the page is left or the window is hidden or minimised. No process
        // reports how much memory a VM uses as it changes.
        LivePage.Attach(this, (shown, cancel) => ViewModel.FollowAsync(App.Cli, shown, cancel));
        Loaded += async (_, _) => await App.Settings.LoadAsync();
        // The report and its rows go when the page is left; a new one is asked for when shown.
        Unloaded += (_, _) => ViewModel.Release();
    }

    private async void OnRefresh(object sender, RoutedEventArgs e) => await ViewModel.RefreshAsync();

    private async void OnLimitChanged(object sender, SelectionChangedEventArgs e)
    {
        // The list is rebuilt whenever the settings change, which also lands here; only a
        // choice that differs from the setting is sent.
        if (LimitBox.SelectedItem is MemoryLimitChoice choice && App.Settings.Loaded && !App.Settings.IsBusy)
        {
            await App.Settings.SetMemoryLimitAsync(choice.Mb);
        }
    }
}
