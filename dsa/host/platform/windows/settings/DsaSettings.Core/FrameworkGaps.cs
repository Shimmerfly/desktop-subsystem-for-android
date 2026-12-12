using System.Diagnostics;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;
using System.Text;

namespace Dsa.Settings.Core;

/// <summary>The few members of newer .NET that the apps use and .NET Framework 4.8 lacks, with
/// the same names and meaning, so the code reads the same on either runtime.</summary>
public static class FrameworkGaps
{
    /// <summary>Whether <paramref name="value"/> occurs in <paramref name="text"/> under
    /// <paramref name="comparison"/>.</summary>
    public static bool Contains(this string text, string value, StringComparison comparison) =>
        text.IndexOf(value, comparison) >= 0;

    /// <summary>Replaces every <paramref name="oldValue"/> with <paramref name="newValue"/>,
    /// finding it under <paramref name="comparison"/>.</summary>
    public static string Replace(this string text, string oldValue, string? newValue, StringComparison comparison)
    {
        if (oldValue.Length == 0)
        {
            throw new ArgumentException("the text to replace is empty", nameof(oldValue));
        }
        var found = text.IndexOf(oldValue, comparison);
        if (found < 0)
        {
            return text;
        }
        var result = new StringBuilder(text.Length);
        var from = 0;
        while (found >= 0)
        {
            result.Append(text, from, found - from).Append(newValue);
            from = found + oldValue.Length;
            found = text.IndexOf(oldValue, from, comparison);
        }
        return result.Append(text, from, text.Length - from).ToString();
    }

    /// <summary>The two sequences side by side, as pairs, up to the shorter one's end.</summary>
    public static IEnumerable<(TFirst First, TSecond Second)> Zip<TFirst, TSecond>(
        this IEnumerable<TFirst> first, IEnumerable<TSecond> second) =>
        first.Zip(second, (a, b) => (a, b));

    /// <summary>The task, or a cancelled one as soon as <paramref name="cancel"/> is cancelled.
    /// Cancelling does not stop <paramref name="task"/> itself.</summary>
    public static Task WaitAsync(this Task task, CancellationToken cancel) =>
        WaitAsync(task, Timeout.InfiniteTimeSpan, cancel);

    /// <summary>The task, or a <see cref="TimeoutException"/> once <paramref name="timeout"/>
    /// has passed first. Waiting out the time does not stop <paramref name="task"/> itself.</summary>
    public static Task WaitAsync(this Task task, TimeSpan timeout) =>
        WaitAsync(task, timeout, CancellationToken.None);

    /// <summary>The task, or a cancelled one, or a <see cref="TimeoutException"/>, whichever
    /// comes first.</summary>
    public static async Task WaitAsync(this Task task, TimeSpan timeout, CancellationToken cancel)
    {
        if (task.IsCompleted || (timeout == Timeout.InfiniteTimeSpan && !cancel.CanBeCanceled))
        {
            await task.ConfigureAwait(false);
            return;
        }
        cancel.ThrowIfCancellationRequested();
        using var stopTimer = new CancellationTokenSource();
        var ended = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        using (cancel.Register(() => ended.TrySetCanceled(cancel)))
        {
            var timer = timeout == Timeout.InfiniteTimeSpan
                ? null
                : Task.Delay(timeout, stopTimer.Token);
            var first = timer is null
                ? await Task.WhenAny(task, ended.Task).ConfigureAwait(false)
                : await Task.WhenAny(task, ended.Task, timer).ConfigureAwait(false);
            stopTimer.Cancel();
            if (first == timer)
            {
                throw new TimeoutException();
            }
            await first.ConfigureAwait(false);
        }
    }

    /// <summary>The task's result, or a <see cref="TimeoutException"/> once
    /// <paramref name="timeout"/> has passed first.</summary>
    public static async Task<T> WaitAsync<T>(this Task<T> task, TimeSpan timeout)
    {
        await WaitAsync((Task)task, timeout, CancellationToken.None).ConfigureAwait(false);
        return await task.ConfigureAwait(false);
    }

    /// <summary>The task's result, or a cancelled task as soon as <paramref name="cancel"/> is
    /// cancelled.</summary>
    public static async Task<T> WaitAsync<T>(this Task<T> task, CancellationToken cancel)
    {
        await WaitAsync((Task)task, Timeout.InfiniteTimeSpan, cancel).ConfigureAwait(false);
        return await task.ConfigureAwait(false);
    }

    /// <summary>The rest of the reader's text. Cancelling ends the wait with
    /// <see cref="OperationCanceledException"/>; the read itself ends when the stream does, as
    /// it does for a process's output once the process ends.</summary>
    public static Task<string> ReadToEndAsync(this TextReader reader, CancellationToken cancel) =>
        Cancellable(reader.ReadToEndAsync(), cancel);

    /// <summary>The reader's next line, or null at the end. Cancelling ends the wait as
    /// <see cref="ReadToEndAsync(TextReader, CancellationToken)"/> does.</summary>
    public static Task<string?> ReadLineAsync(this TextReader reader, CancellationToken cancel) =>
        Cancellable<string?>(reader.ReadLineAsync()!, cancel);

    private static async Task<T> Cancellable<T>(Task<T> task, CancellationToken cancel)
    {
        if (!cancel.CanBeCanceled || task.IsCompleted)
        {
            return await task.ConfigureAwait(false);
        }
        cancel.ThrowIfCancellationRequested();
        var cancelled = new TaskCompletionSource<T>(TaskCreationOptions.RunContinuationsAsynchronously);
        using (cancel.Register(() => cancelled.TrySetCanceled(cancel)))
        {
            return await (await Task.WhenAny(task, cancelled.Task).ConfigureAwait(false)).ConfigureAwait(false);
        }
    }

    /// <summary>Waits for the process to end, through the process's own exit event (Windows
    /// signals the process handle), not by asking it again and again.</summary>
    public static Task WaitForExitAsync(this Process process, CancellationToken cancel = default)
    {
        var exited = new TaskCompletionSource<bool>(TaskCreationOptions.RunContinuationsAsynchronously);
        EventHandler onExit = (_, _) => exited.TrySetResult(true);
        process.Exited += onExit;
        try
        {
            process.EnableRaisingEvents = true;
        }
        catch (InvalidOperationException) when (process.HasExited)
        {
            // The .NET Framework cannot watch a process that ended before it was asked to (one
            // found by its ID, such as a child of a process tree that was ended): it opens the
            // process to watch it and refuses one that is gone. It has ended, which is all this
            // waits for.
            exited.TrySetResult(true);
        }
        // It may have ended before the handler was attached, when no event comes any more.
        if (process.HasExited)
        {
            exited.TrySetResult(true);
        }
        var stop = cancel.CanBeCanceled
            ? cancel.Register(() => exited.TrySetCanceled(cancel))
            : default;
        return Finish();

        async Task Finish()
        {
            try
            {
                await exited.Task.ConfigureAwait(false);
            }
            finally
            {
                stop.Dispose();
                process.Exited -= onExit;
            }
        }
    }

    /// <summary>Ends the process and, when <paramref name="entireProcessTree"/> is set, every
    /// process it started that is still running, as newer .NET does. The children are found
    /// from Windows' process list once, when this is called.</summary>
    public static void Kill(this Process process, bool entireProcessTree)
    {
        if (!entireProcessTree)
        {
            process.Kill();
            return;
        }
        var children = ProcessTree.Descendants(process);
        process.Kill();
        foreach (var child in children)
        {
            using (child)
            {
                try
                {
                    child.Kill();
                }
                catch (Exception e) when (e is InvalidOperationException or System.ComponentModel.Win32Exception)
                {
                    // It ended on its own, or it was never ours to end.
                }
            }
        }
    }
}

/// <summary>The processes a process started, from one snapshot of Windows' process list.</summary>
internal static class ProcessTree
{
    public static List<Process> Descendants(Process root)
    {
        var parents = new List<(int Id, int Parent)>();
        var snapshot = CreateToolhelp32Snapshot(SnapProcess, 0);
        if (snapshot == InvalidHandle)
        {
            return new List<Process>();
        }
        try
        {
            var entry = new ProcessEntry { Size = (uint)Marshal.SizeOf<ProcessEntry>() };
            for (var more = Process32First(snapshot, ref entry); more; more = Process32Next(snapshot, ref entry))
            {
                parents.Add(((int)entry.ProcessId, (int)entry.ParentProcessId));
            }
        }
        finally
        {
            CloseHandle(snapshot);
        }

        var found = new List<Process>();
        var pending = new Queue<Process>();
        pending.Enqueue(root);
        while (pending.Count > 0)
        {
            var parent = pending.Dequeue();
            DateTime parentStart;
            try
            {
                parentStart = parent.StartTime;
            }
            catch (Exception e) when (e is InvalidOperationException or System.ComponentModel.Win32Exception)
            {
                continue;
            }
            foreach (var (id, parentId) in parents)
            {
                if (parentId != parent.Id || id == parent.Id)
                {
                    continue;
                }
                Process child;
                try
                {
                    child = Process.GetProcessById(id);
                    // A process id is reused once its process ends, so a child must have
                    // started after its parent to be the parent's.
                    if (child.StartTime < parentStart)
                    {
                        child.Dispose();
                        continue;
                    }
                }
                catch (Exception e) when (e is ArgumentException or InvalidOperationException or System.ComponentModel.Win32Exception)
                {
                    continue;
                }
                found.Add(child);
                pending.Enqueue(child);
            }
        }
        return found;
    }

    private const uint SnapProcess = 0x00000002;
    private static readonly IntPtr InvalidHandle = new(-1);

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct ProcessEntry
    {
        public uint Size;
        public uint Usage;
        public uint ProcessId;
        public IntPtr DefaultHeapId;
        public uint ModuleId;
        public uint Threads;
        public uint ParentProcessId;
        public int BasePriority;
        public uint Flags;
        [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 260)]
        public string ExeFile;
    }

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern IntPtr CreateToolhelp32Snapshot(uint flags, uint processId);

    [DllImport("kernel32.dll", EntryPoint = "Process32FirstW", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool Process32First(IntPtr snapshot, ref ProcessEntry entry);

    [DllImport("kernel32.dll", EntryPoint = "Process32NextW", CharSet = CharSet.Unicode, SetLastError = true)]
    private static extern bool Process32Next(IntPtr snapshot, ref ProcessEntry entry);

    [DllImport("kernel32.dll", SetLastError = true)]
    private static extern bool CloseHandle(IntPtr handle);
}

/// <summary>Compares by identity, never by value: two equal records are still two items.</summary>
public sealed class ReferenceComparer<T> : IEqualityComparer<T> where T : class
{
    public static readonly ReferenceComparer<T> Instance = new();

    public bool Equals(T? x, T? y) => ReferenceEquals(x, y);

    public int GetHashCode(T obj) => RuntimeHelpers.GetHashCode(obj);
}

/// <summary>A Windows command line from separate arguments, so a child process's
/// <c>CommandLineToArgvW</c> (and the C runtime's parser) gets back exactly the same list.
/// .NET Framework has no <c>ProcessStartInfo.ArgumentList</c>, only the one string.</summary>
public static class CommandLine
{
    /// <summary>The arguments as one command line, each quoted only when it must be.</summary>
    public static string Join(IEnumerable<string> arguments)
    {
        var line = new StringBuilder();
        foreach (var argument in arguments)
        {
            if (line.Length > 0)
            {
                line.Append(' ');
            }
            Append(line, argument);
        }
        return line.ToString();
    }

    /// <summary>Sets <paramref name="start"/>'s arguments to exactly <paramref name="arguments"/>.</summary>
    public static void SetArguments(this ProcessStartInfo start, IEnumerable<string> arguments) =>
        start.Arguments = Join(arguments);

    private static void Append(StringBuilder line, string argument)
    {
        if (argument.Length > 0 && !argument.Any(c => char.IsWhiteSpace(c) || c == '"'))
        {
            line.Append(argument);
            return;
        }
        // Inside quotes, backslashes are literal unless they come before a quote: then each
        // pair is one backslash, and an odd one makes the quote literal.
        line.Append('"');
        var index = 0;
        while (index < argument.Length)
        {
            var backslashes = 0;
            while (index < argument.Length && argument[index] == '\\')
            {
                backslashes++;
                index++;
            }
            if (index == argument.Length)
            {
                line.Append('\\', backslashes * 2);
            }
            else if (argument[index] == '"')
            {
                line.Append('\\', backslashes * 2 + 1).Append('"');
                index++;
            }
            else
            {
                line.Append('\\', backslashes).Append(argument[index]);
                index++;
            }
        }
        line.Append('"');
    }
}
