using System.Windows;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using Dsa.Settings.Core;

namespace Dsa.Settings.Pages;

/// <summary>The Games page, top to bottom: the game controllers, each given to Android or kept
/// away, with a live input test; the apps' keyboard to touch maps, which are made on the game's
/// window; and last game convenience, with "Keep game focus" for the installed games and the
/// apps the user added (games first), an Add app picker, a Remove for each added app, and a
/// Select all that turns every app of the list on, then every one off.</summary>
public partial class GamesPage : Page
{
    private static GamesViewModel ViewModel => App.Games;

    /// <summary>The statuses the app's status watch says: a watch of the page that ended
    /// starts again on the next one.</summary>
    private readonly StatusTurns _turns = new();

    private CancellationTokenSource? _watch;

    public GamesPage()
    {
        InitializeComponent();
        DataContext = ViewModel;
        StatusFollow.Attach(this, _turns.Tell);
        Loaded += async (_, _) =>
        {
            _watch?.Cancel();
            _watch = new CancellationTokenSource();
            var watch = ViewModel.WatchControllersAsync(_turns, _watch.Token);
            // The list follows the apps as they are installed and uninstalled.
            var apps = ViewModel.WatchAppsAsync(_turns, _watch.Token);
            await ViewModel.RefreshAsync();
            await ViewModel.RefreshControlsAsync();
            await Task.WhenAll(watch, apps);
        };
        // The list, the picker and their icons go when the page is left, and neither the
        // controllers nor the apps are watched; they are read afresh when it is shown.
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

    private async void OnAddApp(object sender, RoutedEventArgs e) => await ViewModel.OpenPickerAsync();

    private void OnPickChanged(object sender, RoutedEventArgs e)
    {
        if (sender is ToggleButton { Tag: string package } box)
        {
            ViewModel.SetPicked(package, box.IsChecked == true);
        }
    }

    private async void OnPickerAdd(object sender, RoutedEventArgs e) => await ViewModel.AddPickedAsync();

    private void OnPickerCancel(object sender, RoutedEventArgs e) => ViewModel.ClosePicker();

    private async void OnRemove(object sender, RoutedEventArgs e)
    {
        if (sender is FrameworkElement { Tag: string package })
        {
            await ViewModel.RemoveAsync(package);
        }
    }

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
