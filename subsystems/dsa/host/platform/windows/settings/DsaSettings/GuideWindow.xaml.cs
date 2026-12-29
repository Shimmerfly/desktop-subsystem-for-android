using System.ComponentModel;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Threading;
using Dsa.Settings.Core;
using Wpf.Ui.Appearance;
using Wpf.Ui.Controls;
using TextBlock = System.Windows.Controls.TextBlock;

namespace Dsa.Settings;

/// <summary>Shows a <see cref="SetupGuide"/> over the settings window. Closing it stops what is being
/// done and leaves what was done.</summary>
public partial class GuideWindow : FluentWindow
{
    private readonly SetupGuide _guide;
    private GuideStep? _drawn;

    private GuideWindow(Window owner, SetupGuide guide)
    {
        _guide = guide;
        DataContext = guide;
        InitializeComponent();
        Owner = owner;
        TitleBarActivation.Attach(this);
        SystemThemeWatcher.Watch(this, WindowBackdropType.Mica, true);
        guide.PropertyChanged += OnChanged;
        Loaded += (_, _) => Draw();
        Closed += async (_, _) =>
        {
            guide.PropertyChanged -= OnChanged;
            await guide.LeaveAsync();
        };
    }

    /// <summary>Opens the first setup, from what the user has now.</summary>
    public static async Task OpenAsync(Window owner)
    {
        if (owner.OwnedWindows.OfType<GuideWindow>().FirstOrDefault() is { } open)
        {
            open.Activate();
            return;
        }
        var guide = App.NewSetupGuide();
        try
        {
            await guide.LoadAsync();
        }
        catch (DsaException e)
        {
            await Shell.Tell(guide.Title, Format.Problem(App.Text, e));
            return;
        }
        // It may have been closed, or have opened another one, while dsa answered.
        if (!owner.IsLoaded || guide.Steps.Count == 0 || owner.OwnedWindows.OfType<GuideWindow>().Any())
        {
            return;
        }
        new GuideWindow(owner, guide).ShowDialog();
        // The pages behind show what the first setup changed.
        await App.Settings.LoadAsync();
    }

    private void OnChanged(object? sender, PropertyChangedEventArgs e) => Draw();

    /// <summary>What a step offers is drawn once as it opens, so that the keyboard's focus stays while
    /// a choice changes.</summary>
    private void Draw()
    {
        if (_drawn == _guide.Current || _guide.Current is not { } step)
        {
            return;
        }
        _drawn = step;
        Scroller.ScrollToTop();
        Choices.ItemsSource = step.Choices.Select(choice => Draw(step, choice)).ToList();
        AutomationProperties.SetName(Choices, step.Title);
        // The page changed under whoever does not see it, and the first thing to answer has the focus.
        Announce.Say(this, AccessibleText.Notice(App.Text, step.Title, step.Text));
        Dispatcher.BeginInvoke(() =>
        {
            var first = Choices.Items.OfType<Border>().Select(card => card.Child)
                .OfType<System.Windows.Controls.Primitives.ToggleButton>()
                .FirstOrDefault(button => button.IsEnabled);
            (first ?? (UIElement)NextButton).Focus();
        }, DispatcherPriority.Input);
    }

    private TextBlock Described(string text)
    {
        var block = new TextBlock { Style = (Style)FindResource("CardDescription") };
        Words.Show(block, text);
        return block;
    }

    private UIElement Draw(GuideStep step, GuideChoice choice)
    {
        var title = new TextBlock { Style = (Style)FindResource("CardTitle") };
        Words.Show(title, choice.Title);
        var mark = Described(App.Text.Get("Guide_Recommended"));
        mark.Margin = new Thickness(8, 2, 0, 0);
        var head = new StackPanel { Orientation = Orientation.Horizontal };
        head.Children.Add(title);
        head.Children.Add(mark);
        var words = new StackPanel { Margin = new Thickness(4, 0, 0, 0) };
        words.Children.Add(head);
        if (choice.HasText)
        {
            words.Children.Add(Described(choice.Text));
        }
        if (choice.HasNote)
        {
            words.Children.Add(Described(choice.Note));
        }
        var folder = Described("");
        words.Children.Add(folder);

        System.Windows.Controls.Primitives.ToggleButton button = step.IsSingle
            ? new SettingRadioButton { GroupName = "Guide" }
            : new SettingCheckBox();
        button.Content = words;
        button.IsEnabled = choice.CanChange;
        button.VerticalContentAlignment = VerticalAlignment.Top;
        void Show()
        {
            button.IsChecked = choice.IsChosen;
            mark.Visibility = choice.IsRecommended ? Visibility.Visible : Visibility.Collapsed;
            Words.Show(folder, choice.Folder);
            folder.Visibility = choice is { IsChosen: true, Folder: not null } ? Visibility.Visible : Visibility.Collapsed;
            AutomationProperties.SetName(button, choice.IsRecommended
                ? AccessibleText.ItemName(App.Text, "Guide_Recommended", choice.Title)
                : choice.Title);
            AutomationProperties.SetHelpText(button, string.Join(" ",
                new[] { choice.Text, choice.Note, folder.IsVisible ? choice.Folder ?? "" : "" }.Where(part => part.Length > 0)));
        }
        button.Click += (_, _) =>
        {
            step.Choose(choice, button.IsChecked == true);
            if (choice is { TakesFolder: true, IsChosen: true } && FolderPicker.Pick(this) is { } picked)
            {
                choice.Take(picked);
            }
            Show();
        };
        choice.PropertyChanged += (_, _) => Show();
        Show();
        return new Border
        {
            Padding = new Thickness(12, 10, 12, 10),
            Margin = new Thickness(0, 0, 0, 4),
            CornerRadius = (CornerRadius)FindResource("CardCornerRadius"),
            BorderThickness = new Thickness(1),
            Child = button,
            Style = CardStyle,
        };
    }

    /// <summary>The colours of a card, which follow the theme and high contrast.</summary>
    private static Style CardStyle
    {
        get
        {
            var style = new Style(typeof(Border));
            style.Setters.Add(new Setter(Border.BackgroundProperty, new DynamicResourceExtension("CardBackgroundFillColorDefaultBrush")));
            style.Setters.Add(new Setter(Border.BorderBrushProperty, new DynamicResourceExtension("CardStrokeColorDefaultBrush")));
            return style;
        }
    }

    private async void OnStep(object sender, RoutedEventArgs e)
    {
        if (sender is FrameworkElement { DataContext: GuideEntry entry })
        {
            await _guide.OpenAsync(entry.Step);
        }
    }

    private async void OnBack(object sender, RoutedEventArgs e) => await _guide.BackAsync();

    /// <summary>While something is being done the button stops it, and the window stays to show how it
    /// ended.</summary>
    private void OnLeave(object sender, RoutedEventArgs e)
    {
        if (_guide.IsWorking)
        {
            _guide.Stop();
        }
        else
        {
            Close();
        }
    }

    private async void OnNext(object sender, RoutedEventArgs e) => await _guide.NextAsync();

    private void OnTerms(object sender, RoutedEventArgs e)
    {
        if (sender is FrameworkElement { Tag: string url })
        {
            Shell.OpenWebPage(url);
        }
    }
}
