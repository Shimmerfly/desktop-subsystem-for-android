using System.Windows;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using Dsa.Settings.Core;

namespace Dsa.Settings.Pages;

/// <summary>The Games page: game convenience, with "Keep game focus" for each installed app
/// (games first) and a Select all that turns every app on, then every app off; the game
/// controllers, each given to Android or kept away, with a live input test; and the apps'
/// keyboard to touch maps, which are made on the game's window.</summary>
public partial class GamesPage : Page
{
    private static GamesViewModel ViewModel => App.Games;

    /// <summary>How long the controller watch waits before it watches again.</summary>
    private static readonly TimeSpan WatchRetry = TimeSpan.FromSeconds(3);

    private CancellationTokenSource? _watch;

    public GamesPage()
    {
        InitializeComponent();
        DataContext = ViewModel;
        Loaded += async (_, _) =>
        {
            _watch?.Cancel();
            _watch = new CancellationTokenSource();
            var watch = ViewModel.WatchControllersAsync(WatchRetry, _watch.Token);
            await ViewModel.RefreshAsync();
            await ViewModel.RefreshControlsAsync();
            await watch;
        };
        // The list and its icons go when the page is left, and the controllers are no longer
        // watched; they are read afresh when it is shown.
        Unloaded += (_, _) =>
        {
            _watch?.Cancel();
            _watch = null;
            ViewModel.Release();
        };
    }

    private async void OnRefresh(object sender, RoutedEventArgs e)
    {
        await ViewModel.RefreshAsync();
        await ViewModel.RefreshControlsAsync();
    }

    private async void OnSelectAll(object sender, RoutedEventArgs e) => await ViewModel.SelectAllAsync();

    private async void OnKeepFocusChanged(object sender, RoutedEventArgs e)
    {
        if (sender is ToggleButton { Tag: string package } toggle)
        {
            await ViewModel.SetKeepFocusAsync(package, toggle.IsChecked == true);
        }
    }

    private async void OnControllerAndroidChanged(object sender, RoutedEventArgs e)
    {
        if (sender is ToggleButton { Tag: string key } toggle)
        {
            await ViewModel.SetControllerAndroidAsync(key, toggle.IsChecked == true);
        }
    }

    private async void OnRumble(object sender, RoutedEventArgs e)
    {
        if (sender is FrameworkElement { Tag: string key })
        {
            await ViewModel.RumbleAsync(key);
        }
    }

    private async void OnKeyMapChanged(object sender, RoutedEventArgs e)
    {
        if (sender is ToggleButton { Tag: string package } toggle)
        {
            await ViewModel.SetKeyMapOnAsync(package, toggle.IsChecked == true);
        }
    }

    private async void OnDeleteKeyMap(object sender, RoutedEventArgs e)
    {
        if (sender is FrameworkElement { Tag: string package })
        {
            await ViewModel.DeleteKeyMapAsync(package);
        }
    }

    private async void OnExportKeyMap(object sender, RoutedEventArgs e)
    {
        if (sender is not FrameworkElement { Tag: string package })
        {
            return;
        }
        var dialog = new Microsoft.Win32.SaveFileDialog
        {
            Title = App.Text.Get("GamesKeyMap_ExportTitle"),
            FileName = package + ".keymap.json",
            DefaultExt = ".json",
            Filter = App.Text.Get("GamesKeyMap_FileFilter") + "|*.json",
        };
        if (dialog.ShowDialog(Window.GetWindow(this)) == true)
        {
            await ViewModel.ExportKeyMapAsync(package, dialog.FileName);
        }
    }

    private async void OnImportKeyMap(object sender, RoutedEventArgs e)
    {
        var dialog = new Microsoft.Win32.OpenFileDialog
        {
            Title = App.Text.Get("GamesKeyMap_ImportTitle"),
            DefaultExt = ".json",
            Filter = App.Text.Get("GamesKeyMap_FileFilter") + "|*.json",
        };
        if (dialog.ShowDialog(Window.GetWindow(this)) == true)
        {
            await ViewModel.ImportKeyMapAsync(dialog.FileName);
        }
    }
}
