using System.Text;
using System.Text.RegularExpressions;

namespace Dsa.Settings.Core.Tests;

/// <summary>Members of newer .NET that the tests use and .NET Framework 4.8 lacks, with the
/// same names and meaning, so the tests read the same as they did.</summary>
internal static class FrameworkTestGaps
{
    public static void Deconstruct<TKey, TValue>(this KeyValuePair<TKey, TValue> pair, out TKey key, out TValue value)
    {
        key = pair.Key;
        value = pair.Value;
    }

    public static TValue? GetValueOrDefault<TKey, TValue>(this Dictionary<TKey, TValue> dictionary, TKey key)
        where TKey : notnull =>
        dictionary.TryGetValue(key, out var value) ? value : default;

    public static TValue GetValueOrDefault<TKey, TValue>(this Dictionary<TKey, TValue> dictionary, TKey key, TValue fallback)
        where TKey : notnull =>
        dictionary.TryGetValue(key, out var value) ? value : fallback;

    /// <summary>The groups of a match, as GroupCollection.Values.</summary>
    public static IEnumerable<Group> Values(this GroupCollection groups) => groups.Cast<Group>();

    public static IOrderedEnumerable<T> Order<T>(this IEnumerable<T> items) => items.OrderBy(item => item);

    public static bool Contains(this string text, char value) => text.IndexOf(value) >= 0;

    public static bool StartsWith(this string text, char value) => text.Length > 0 && text[0] == value;

    public static bool EndsWith(this string text, char value) => text.Length > 0 && text[text.Length - 1] == value;

    public static string[] Split(this string text, string separator, StringSplitOptions options = StringSplitOptions.None) =>
        text.Split(new[] { separator }, options);

    public static string[] Split(this string text, char separator, StringSplitOptions options) =>
        text.Split(new[] { separator }, options);

    public static string[] Split(this string text, char separator, int count, StringSplitOptions options = StringSplitOptions.None) =>
        text.Split(new[] { separator }, count, options);

    public static IEnumerable<TResult> Select<TResult>(this MatchCollection matches, Func<Match, TResult> selector) =>
        matches.Cast<Match>().Select(selector);

    public static IEnumerable<Match> Where(this MatchCollection matches, Func<Match, bool> predicate) =>
        matches.Cast<Match>().Where(predicate);

    public static IEnumerable<TResult> SelectMany<TResult>(this MatchCollection matches, Func<Match, IEnumerable<TResult>> selector) =>
        matches.Cast<Match>().SelectMany(selector);

    public static bool Any(this MatchCollection matches, Func<Match, bool> predicate) =>
        matches.Cast<Match>().Any(predicate);

    public static List<Match> ToList(this MatchCollection matches) => matches.Cast<Match>().ToList();
}

/// <summary>Static members of newer .NET the tests use, which no extension can add.</summary>
internal static class Compat
{
    /// <summary>Every value of <typeparamref name="T"/>, as Enum.GetValues&lt;T&gt;().</summary>
    public static T[] EnumValues<T>() where T : struct, Enum => (T[])Enum.GetValues(typeof(T));

    /// <summary>A new empty folder under the temporary folder, as Directory.CreateTempSubdirectory.</summary>
    public static DirectoryInfo CreateTempSubdirectory(string prefix) =>
        Directory.CreateDirectory(Path.Combine(Path.GetTempPath(), prefix + Path.GetRandomFileName()));

    /// <summary><paramref name="path"/> relative to <paramref name="relativeTo"/>, as
    /// Path.GetRelativePath, for a path inside that folder.</summary>
    public static string GetRelativePath(string relativeTo, string path)
    {
        var root = Path.GetFullPath(relativeTo).TrimEnd(Path.DirectorySeparatorChar) + Path.DirectorySeparatorChar;
        var full = Path.GetFullPath(path);
        return full.StartsWith(root, StringComparison.OrdinalIgnoreCase) ? full.Substring(root.Length) : full;
    }

    /// <summary>ISO 8859-1, one byte for each of the first 256 characters, as Encoding.Latin1.</summary>
    public static Encoding Latin1 => Encoding.GetEncoding(28591);
}
