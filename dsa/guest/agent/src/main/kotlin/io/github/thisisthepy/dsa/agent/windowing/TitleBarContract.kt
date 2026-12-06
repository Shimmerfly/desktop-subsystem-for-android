package io.github.thisisthepy.dsa.agent.windowing

/**
 * Which tasks draw in the title bar of their host window as if their app had asked for it.
 * The agent keeps one of these for the apps the host forces the contract on, and one for the
 * apps the host names as drawing there by the contract themselves once their tasks get the
 * caption bar insets of Android's own desktop windows ([CaptionInsets.update]'s `desktop`):
 * both are settled the same way, when a task is first seen.
 *
 * On Android's own desktop windows an app puts its controls in the title bar row, as a desktop
 * browser puts its tabs there, by asking for a transparent caption bar background
 * (WindowInsetsController's APPEARANCE_TRANSPARENT_CAPTION_BAR_BACKGROUND). Some apps with such
 * a top bar never ask: Firefox lays its tab strip out below its system bar insets, so under the
 * host's title bar its tabs sit in a row of their own. The host names the apps the user (or the
 * host's built-in list) forces the contract on ([hostSays]); a task of one of them gets no top
 * inset at all ([CaptionInsets.update]'s `forced`), so its top bar starts at the window's top
 * edge under the band, and the host is told the task draws its own title bar, with its controls
 * in the band read from its accessibility nodes ([io.github.thisisthepy.dsa.agent.accessibility.CaptionNodes]).
 *
 * The choice is settled when the agent first sees a task ([tasks]) and stays for as long as
 * the task lives, for the reason [BelowTitleBar] gives: an app lays a screen out for the insets
 * it had when the screen was made, so a change under a running task would leave the screen with
 * its top bar under the band or a gap above it. A change of the setting counts for the tasks
 * that start after it.
 *
 * Not thread safe: the agent calls it from one thread.
 */
class TitleBarContract {
    private var packages: Set<String> = emptySet()

    /** Each running task, and whether its app had the contract forced when it started. */
    private val settled = HashMap<Int, Boolean>()

    /** The host says which apps have the contract forced. The list replaces the one before. */
    fun hostSays(packages: Collection<String>) {
        this.packages = packages.toSet()
    }

    /**
     * The tasks among [running] (each with the package of its app, null while unknown) whose
     * apps have the contract forced. A task seen for the first time is settled by the list the
     * host last gave; a task whose package is not known yet waits until it is. Forgets the
     * tasks that ended.
     */
    fun tasks(running: Map<Int, String?>): Set<Int> {
        settled.keys.retainAll(running.keys)
        for ((taskId, packageName) in running) {
            if (taskId !in settled && packageName != null) settled[taskId] = packageName in packages
        }
        return settled.filterValues { it }.keys.toSet()
    }
}
