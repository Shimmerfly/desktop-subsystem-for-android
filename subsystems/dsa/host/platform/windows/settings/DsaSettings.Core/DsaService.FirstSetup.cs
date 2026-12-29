using System.Text.Json;

namespace Dsa.Settings.Core;

/// <summary>The first setup, which <c>dsa first-setup</c> describes and carries out.</summary>
public sealed partial class DsaService
{
    /// <summary>Whether it is due, and its steps with what each offers now.</summary>
    public Task<JsonElement> FirstSetupAsync() => RunJsonAsync("first-setup", "status");

    /// <summary>What <paramref name="choices"/> would download.</summary>
    public Task<JsonElement> FirstSetupDownloadsAsync(IEnumerable<string> choices) =>
        RunJsonAsync(new[] { "first-setup", "downloads" }.Concat(choices).ToArray());

    /// <summary>It was closed or put off: it does not open by itself again.</summary>
    public Task CloseFirstSetupAsync() => RunJsonAsync("first-setup", "close");
}
