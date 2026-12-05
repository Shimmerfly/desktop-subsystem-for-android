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
        // The numbers are live: the report is read at once when the page is seen and then once
        // a second while it stays seen, and not at all while the page is left or the window is
        // hidden or minimised. No process reports how much memory a VM uses as it changes.
        LivePage.Attach(this, ViewModel.RefreshAsync);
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
