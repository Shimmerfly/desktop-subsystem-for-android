using System.Collections.ObjectModel;
using System.Globalization;
using System.Text.Json;

namespace Dsa.Settings.Core;

/// <summary>Runs a dsa command that works through several things and says how each goes.</summary>
public interface IGuideWork
{
    /// <summary>Gives each line dsa prints to <paramref name="line"/> as it comes, until dsa ends.
    /// Once <paramref name="stop"/> is canceled dsa is told so and ends by itself, with what it was
    /// doing put away; it is never killed.</summary>
    Task FollowAsync(IReadOnlyList<string> args, Action<string> line, CancellationToken stop);
}

/// <summary>The first setup: the recommended first choices, step by step. The last step sums up what
/// was chosen, and then all of it is done, with one start of Android for everything. It opens once
/// by itself after a new installation, can be left at any time, and is opened again from the
/// settings. Which steps there are, what each offers and in which order it is done is what
/// <c>dsa first-setup</c> says; the words and the way through it are here.</summary>
public sealed class SetupGuide : ObservableObject
{
    private readonly DsaService _service;
    private readonly IGuideWork _work;
    private readonly ITextSource _text;
    private int _furthest;
    private bool _isLeft;
    private CancellationTokenSource? _stop;

    public SetupGuide(DsaService service, IGuideWork work, ITextSource text)
    {
        _service = service;
        _work = work;
        _text = text;
    }

    public string Title => _text.Get("FirstSetup_Title");

    public IReadOnlyList<GuideStep> Steps { get; private set; } = Array.Empty<GuideStep>();

    public GuideStep? Current { get; private set; }

    private int At => Current is null ? 0 : Math.Max(0, Steps.ToList().IndexOf(Current));

    public bool IsLast => Steps.Count > 0 && At == Steps.Count - 1;

    /// <summary>The steps as the list beside them shows them. One that was not reached cannot be
    /// opened.</summary>
    public IReadOnlyList<GuideEntry> Entries => Steps
        .Select((step, at) => new GuideEntry(step, step == Current, IsChoosing && at <= _furthest)).ToList();

    /// <summary>What was chosen in each step before the last one.</summary>
    public IReadOnlyList<GuideLine> Summary => IsLast && IsChoosing
        ? Steps.Where(step => step.Choices.Count > 0).Select(step => new GuideLine(step.Title, step.Answer(_text))).ToList()
        : Array.Empty<GuideLine>();

    /// <summary>What is downloaded, from whom and how large, and whose terms apply; shown in the
    /// last step before anything is.</summary>
    public IReadOnlyList<GuideDownload> Downloads { get; private set; } = Array.Empty<GuideDownload>();

    public bool HasDownloads => IsLast && IsChoosing && Downloads.Count > 0;

    /// <summary>Going on accepts somebody's terms.</summary>
    public bool HasTerms => HasDownloads && Downloads.Any(download => download.HasTerms);

    /// <summary>Why it cannot go on as it is, or an empty text.</summary>
    public string Problem { get; private set; } = "";

    public bool HasProblem => Problem.Length > 0;

    public ObservableCollection<GuideTask> Tasks { get; } = new();

    /// <summary>What was chosen is being done, or was.</summary>
    public bool HasBegun { get; private set; }

    public bool IsWorking { get; private set; }

    public bool IsStopping => IsWorking && _stop is { IsCancellationRequested: true };

    /// <summary>What the last step needs is being asked.</summary>
    public bool IsAsking { get; private set; }

    public bool IsChoosing => !HasBegun;

    private bool WasCanceled { get; set; }

    private bool HasFailed { get; set; }

    public bool IsDone => HasBegun && !IsWorking && !WasCanceled && !HasFailed;

    /// <summary>How it ended, in a sentence; empty until then.</summary>
    public string Result => !HasBegun || IsWorking ? ""
        : WasCanceled ? _text.Get("FirstSetup_CanceledText")
        : HasFailed ? _text.Get("FirstSetup_SomeFailed")
        : _text.Get("FirstSetup_AllDone");

    public bool HasResult => Result.Length > 0;

    public bool CanGoBack => IsChoosing && At > 0;

    public bool HasNext => IsChoosing || (!IsWorking && !IsDone);

    public bool CanGoOn => Current is not null && !IsAsking && !IsWorking;

    public string NextText => _text.Get(
        HasBegun ? "Guide_Retry"
        : !IsLast ? "Guide_Next"
        : Downloads.Count > 0 ? "FirstSetup_Go" : "FirstSetup_Finish");

    public string LeaveText => _text.Get(
        IsStopping ? "FirstSetup_Stopping" : IsWorking ? "CancelButton" : IsChoosing ? "Guide_Later" : "Guide_Close");

    public bool CanLeave => !IsStopping;

    /// <summary>Reads what there is to choose, from the start.</summary>
    public async Task LoadAsync()
    {
        var json = await _service.FirstSetupAsync().ConfigureAwait(true);
        Steps = json.TryGetProperty("steps", out var steps) && steps.ValueKind == JsonValueKind.Array
            ? steps.EnumerateArray().Select(step => new GuideStep(step, _text)).ToList()
            : Array.Empty<GuideStep>();
        foreach (var step in Steps)
        {
            step.PropertyChanged += (_, _) => Recommend();
        }
        Current = Steps.FirstOrDefault();
        _furthest = 0;
        Recommend();
    }

    /// <summary>What is recommended can hang on what was chosen elsewhere.</summary>
    private void Recommend()
    {
        var chosen = new HashSet<string>(Chosen);
        foreach (var choice in Steps.SelectMany(step => step.Choices))
        {
            choice.RecommendFor(chosen);
        }
        Problem = "";
        ChangedAll();
    }

    private IEnumerable<string> Chosen => Steps.SelectMany(step => step.Chosen).Select(choice => choice.Id);

    public async Task OpenAsync(GuideStep step)
    {
        if (Entries.Any(entry => entry.Step == step && entry.CanOpen))
        {
            await ToAsync(step).ConfigureAwait(true);
        }
    }

    public async Task BackAsync()
    {
        if (CanGoBack)
        {
            await ToAsync(Steps[At - 1]).ConfigureAwait(true);
        }
    }

    /// <summary>Goes to the next step, or does what was chosen, or what of it is missing.</summary>
    public async Task NextAsync()
    {
        if (!CanGoOn || IsDone)
        {
            return;
        }
        if (HasBegun || IsLast)
        {
            await CarryOutAsync().ConfigureAwait(true);
            return;
        }
        if (Current!.Chosen.Any(choice => choice is { TakesFolder: true, Folder: null }))
        {
            Problem = _text.Get("FirstSetup_ArmFolder_Needed");
            ChangedAll();
            return;
        }
        await ToAsync(Steps[At + 1]).ConfigureAwait(true);
    }

    private async Task ToAsync(GuideStep step)
    {
        Current = step;
        Problem = "";
        _furthest = Math.Max(_furthest, At);
        if (!IsLast)
        {
            ChangedAll();
            return;
        }
        Downloads = Array.Empty<GuideDownload>();
        IsAsking = true;
        ChangedAll();
        try
        {
            var json = await _service.FirstSetupDownloadsAsync(Words()).ConfigureAwait(true);
            Downloads = json.TryGetProperty("downloads", out var list) && list.ValueKind == JsonValueKind.Array
                ? list.EnumerateArray().Select(one => new GuideDownload(one, TitleOf, _text)).ToList()
                : Array.Empty<GuideDownload>();
        }
        catch (DsaException e)
        {
            Problem = Format.Problem(_text, e);
        }
        IsAsking = false;
        ChangedAll();
    }

    /// <summary>The choices as <c>dsa first-setup</c> takes them.</summary>
    private List<string> Words()
    {
        var words = Chosen.ToList();
        if (Steps.SelectMany(step => step.Chosen).FirstOrDefault(choice => choice is { TakesFolder: true, Folder: not null }) is { } own)
        {
            words.Add("--arm-folder");
            words.Add(own.Folder!);
        }
        return words;
    }

    /// <summary>What a task is called: the choice it carries out, or its own words.</summary>
    private string TitleOf(string id) => id switch
    {
        "computer" => _text.Get("FirstSetup_Computer"),
        "restart" => _text.Get("FirstSetup_Restart"),
        _ => Steps.SelectMany(step => step.Choices).FirstOrDefault(choice => choice.Id == id)?.Title ?? id,
    };

    private async Task CarryOutAsync()
    {
        _isLeft = true;
        HasBegun = true;
        IsWorking = true;
        WasCanceled = false;
        HasFailed = false;
        Problem = "";
        Tasks.Clear();
        _stop = new CancellationTokenSource();
        ChangedAll();
        var args = new List<string> { "first-setup", "apply" };
        args.AddRange(Words());
        // The last step showed whose terms apply, and the user went on.
        args.AddRange(new[] { "--cancel-with-input", "--yes", "--json" });
        var finished = false;
        try
        {
            await _work.FollowAsync(args, line => finished |= Take(line), _stop.Token).ConfigureAwait(true);
        }
        catch (Exception e)
        {
            Problem = Format.Problem(_text, e);
        }
        HasFailed |= !finished && !WasCanceled;
        IsWorking = false;
        _stop = null;
        ChangedAll();
    }

    /// <summary>Reads one line of <c>dsa first-setup apply --json</c>; whether it was the last.</summary>
    private bool Take(string line)
    {
        JsonElement json;
        try
        {
            using var document = JsonDocument.Parse(line);
            json = document.RootElement.Clone();
        }
        catch (JsonException)
        {
            return false;
        }
        if (json.ValueKind != JsonValueKind.Object)
        {
            return false;
        }
        if (json.TryGetProperty("tasks", out var tasks) && tasks.ValueKind == JsonValueKind.Array)
        {
            foreach (var id in tasks.EnumerateArray().Select(task => task.GetString() ?? ""))
            {
                Tasks.Add(new GuideTask(id, TitleOf(id), _text));
            }
            return false;
        }
        if (json.TryGetProperty("finished", out _))
        {
            WasCanceled = json.TryGetProperty("canceled", out var canceled) && canceled.ValueKind == JsonValueKind.True;
            HasFailed = json.TryGetProperty("failed", out var failed) && failed.ValueKind == JsonValueKind.Number && failed.GetInt32() > 0;
            return true;
        }
        if (json.TryGetProperty("task", out var name) && Tasks.FirstOrDefault(task => task.Id == name.GetString()) is { } one)
        {
            one.Take(json);
            if (one.State == GuideTaskState.NotNeeded)
            {
                Tasks.Remove(one);
            }
        }
        return false;
    }

    /// <summary>Stops what is being done. What is done already stays.</summary>
    public void Stop()
    {
        if (IsWorking && !IsStopping)
        {
            _stop?.Cancel();
            ChangedAll();
        }
    }

    /// <summary>The user closed it: what is being done stops, nothing else changes, and it does not
    /// open by itself again.</summary>
    public async Task LeaveAsync()
    {
        Stop();
        if (_isLeft || Steps.Count == 0)
        {
            return;
        }
        _isLeft = true;
        try
        {
            await _service.CloseFirstSetupAsync().ConfigureAwait(true);
        }
        catch (DsaException)
        {
            // The service is away, so it opens once more the next time.
        }
    }
}

/// <summary>A step in the list beside the open one.</summary>
public sealed record GuideEntry(GuideStep Step, bool IsCurrent, bool CanOpen)
{
    public string Title => Step.Title;
}

/// <summary>A step and what was chosen in it.</summary>
public sealed record GuideLine(string Title, string Value);

/// <summary>Something that is downloaded: from whom and how large, and whose terms apply.</summary>
public sealed class GuideDownload
{
    public GuideDownload(JsonElement json, Func<string, string> title, ITextSource text)
    {
        string Read(string name) =>
            json.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.String ? value.GetString()! : "";
        Title = title(Read("id"));
        var from = Read("from");
        Detail = json.TryGetProperty("size", out var size) && size.ValueKind == JsonValueKind.Number
            ? string.Format(CultureInfo.CurrentCulture, text.Get("FirstSetup_Download_Size"), from,
                Math.Max(1, size.GetInt64() >> 20).ToString("N0", CultureInfo.CurrentCulture))
            : string.Format(CultureInfo.CurrentCulture, text.Get("FirstSetup_Download"), from);
        var terms = Read("terms_url");
        TermsUrl = terms.StartsWith("https://", StringComparison.OrdinalIgnoreCase) ? terms : "";
    }

    public string Title { get; }
    public string Detail { get; }
    public string TermsUrl { get; }
    public bool HasTerms => TermsUrl.Length > 0;
}

/// <summary>A step: what it is about, and what is chosen there.</summary>
public sealed class GuideStep : ObservableObject
{
    public GuideStep(JsonElement json, ITextSource text)
    {
        Id = json.TryGetProperty("id", out var id) ? id.GetString() ?? "" : "";
        IsSingle = json.TryGetProperty("single", out var single) && single.ValueKind == JsonValueKind.True;
        var (title, words) = Id switch
        {
            "google" => ("FirstSetup_Google", "FirstSetup_Google_Text"),
            "stores" => ("FirstSetup_Stores", "FirstSetup_Stores_Text"),
            "arm" => ("FirstSetup_Arm", "FirstSetup_Arm_Text"),
            "video" => ("FirstSetup_Video", "FirstSetup_Video_Text"),
            "computer" => ("FirstSetup_Computer", "FirstSetup_Computer_Text"),
            "check" => ("Guide_Check", "FirstSetup_Check_Text"),
            _ => ("FirstSetup_Welcome", "FirstSetup_Welcome_Text"),
        };
        Title = text.Get(title);
        Text = text.Get(words);
        Choices = json.TryGetProperty("choices", out var choices) && choices.ValueKind == JsonValueKind.Array
            ? choices.EnumerateArray().Select(choice => new GuideChoice(choice, text)).ToList()
            : Array.Empty<GuideChoice>();
    }

    public string Id { get; }
    public string Title { get; }
    public string Text { get; }

    /// <summary>One of the choices is made, and not any number of them.</summary>
    public bool IsSingle { get; }

    public IReadOnlyList<GuideChoice> Choices { get; }

    public IEnumerable<GuideChoice> Chosen => Choices.Where(choice => choice.IsChosen);

    /// <summary>What was chosen here, in a line.</summary>
    public string Answer(ITextSource text)
    {
        var all = Chosen.Select(choice => choice.Title).ToList();
        return all.Count == 0
            ? text.Get("Guide_None")
            : string.Join(CultureInfo.CurrentUICulture.TextInfo.ListSeparator + " ", all);
    }

    public void Choose(GuideChoice choice, bool on)
    {
        if (!choice.CanChange)
        {
            return;
        }
        if (IsSingle)
        {
            foreach (var other in Choices.Where(other => other != choice))
            {
                other.IsChosen = false;
            }
        }
        choice.IsChosen = on || IsSingle;
        ChangedAll();
    }
}

/// <summary>Something that is chosen or not.</summary>
public sealed class GuideChoice : ObservableObject
{
    private readonly bool _recommended;
    private readonly string? _unless;
    private bool _isChosen;

    public GuideChoice(JsonElement json, ITextSource text)
    {
        string? Read(string name) =>
            json.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.String ? value.GetString() : null;
        bool Is(string name) => json.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.True;
        Id = Read("id") ?? "";
        (Title, Text) = Words(Id, Read("name"), text);
        _recommended = Is("recommended");
        _unless = Read("unless");
        _isChosen = Is("chosen");
        TakesFolder = Is("needs_folder");
        var can = Read("can");
        CanChange = can is null or "choose";
        Note = can switch
        {
            "installed" => text.Get("AltStore_Installed"),
            "managed" => text.Get("Managed_ByOrganization"),
            "rival" => text.Get("FirstSetup_Rival"),
            "as-app" => text.Get("FirstSetup_MicrogApp"),
            _ => "",
        };
        IsRecommended = _recommended;
    }

    /// <summary>What a choice is called and what it says of itself. <paramref name="name"/> is the
    /// proper name of what it installs or uses.</summary>
    private static (string Title, string Text) Words(string id, string? name, ITextSource text) => id switch
    {
        "google-play" => (name ?? id, text.Get("FirstSetup_GooglePlay_Text")),
        "microg" => (name ?? id, text.Get("FirstSetup_Microg_Text")),
        "no-google" => (text.Get("FirstSetup_NoGoogle"), text.Get("FirstSetup_NoGoogle_Text")),
        "arm-default" => (name is null
            ? text.Get("FirstSetup_ArmDefault")
            : string.Format(CultureInfo.CurrentCulture, text.Get("FirstSetup_ArmDefault_Named"), name),
            text.Get("FirstSetup_ArmDefault_Text")),
        "arm-google" => (text.Get("FirstSetup_ArmGoogle"), text.Get("FirstSetup_ArmGoogle_Text")),
        "arm-own" => (text.Get("FirstSetup_ArmOwn"), text.Get("FirstSetup_ArmOwn_Text")),
        "arm-off" => (text.Get("FirstSetup_ArmOff"), text.Get("FirstSetup_ArmOff_Text")),
        "widevine" => (text.Get("FirstSetup_Widevine"), text.Get("FirstSetup_Widevine_Text")),
        "start-at-sign-in" => (text.Get("FirstSetup_StartAtSignIn"), text.Get("FirstSetup_StartAtSignIn_Text")),
        _ when id.StartsWith("folder-", StringComparison.Ordinal) => (text.Get("Folder_" + id.Substring("folder-".Length)), ""),
        _ => (name ?? id, text.Get("FirstSetup_Store_" + id)),
    };

    public string Id { get; }
    public string Title { get; }
    public string Text { get; }
    public bool HasText => Text.Length > 0;

    /// <summary>Why it cannot be changed here, or an empty text.</summary>
    public string Note { get; }
    public bool HasNote => Note.Length > 0;
    public bool CanChange { get; }
    public bool IsRecommended { get; private set; }

    /// <summary>The user points at a folder with it.</summary>
    public bool TakesFolder { get; }

    /// <summary>The folder the user pointed at, or null.</summary>
    public string? Folder { get; private set; }

    public bool IsChosen
    {
        get => _isChosen;
        internal set
        {
            if (_isChosen != value)
            {
                _isChosen = value;
                Changed();
            }
        }
    }

    internal void RecommendFor(ISet<string> chosen)
    {
        var now = _recommended && (_unless is null || !chosen.Contains(_unless));
        if (now != IsRecommended)
        {
            IsRecommended = now;
            Changed(nameof(IsRecommended));
        }
    }

    public void Take(string folder)
    {
        Folder = folder;
        Changed(nameof(Folder));
    }
}

public enum GuideTaskState
{
    Waiting,
    Working,
    Done,
    Failed,
    Canceled,
    NotNeeded,
}

/// <summary>Something that is done once all was chosen.</summary>
public sealed class GuideTask : ObservableObject
{
    private readonly ITextSource _text;

    public GuideTask(string id, string title, ITextSource text)
    {
        Id = id;
        Title = title;
        _text = text;
    }

    public string Id { get; }
    public string Title { get; }
    public GuideTaskState State { get; private set; }

    /// <summary>How far it is, where that is known.</summary>
    public int? Percent { get; private set; }

    /// <summary>Why it was not done, or an empty text.</summary>
    public string Problem { get; private set; } = "";
    public bool IsWorking => State == GuideTaskState.Working;
    public bool IsDone => State == GuideTaskState.Done;
    public bool HasFailed => State == GuideTaskState.Failed;

    public string StateText => State switch
    {
        GuideTaskState.Working when Percent is { } percent =>
            string.Format(CultureInfo.CurrentCulture, _text.Get("Guide_Working_Percent"), percent),
        GuideTaskState.Working => _text.Get("Guide_Working"),
        GuideTaskState.Done => _text.Get("Guide_Done"),
        GuideTaskState.Failed => string.Format(CultureInfo.CurrentCulture, _text.Get("FirstSetup_Failed"), Problem),
        GuideTaskState.Canceled => _text.Get("FirstSetup_Canceled"),
        _ => _text.Get("Guide_Waiting"),
    };

    internal void Take(JsonElement json)
    {
        State = (json.TryGetProperty("state", out var state) ? state.GetString() : null) switch
        {
            "working" => GuideTaskState.Working,
            "done" => GuideTaskState.Done,
            "failed" => GuideTaskState.Failed,
            "canceled" => GuideTaskState.Canceled,
            "not-needed" => GuideTaskState.NotNeeded,
            _ => State,
        };
        Percent = json.TryGetProperty("percent", out var percent) && percent.ValueKind == JsonValueKind.Number
            ? percent.GetInt32()
            : null;
        Problem = json.TryGetProperty("problem", out var problem) ? problem.GetString() ?? "" : "";
        ChangedAll();
    }
}
