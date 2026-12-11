package io.github.thisisthepy.dsa.agent.memory

/**
 * The guest's side of trimming the apps the user cannot see. A trim is carried out by a script
 * init runs as the shell when a request property changes, which answers in a property of its
 * own: the agent, a platform app, may not ask the activity manager for it itself. The answer
 * reaches the agent from the control daemon, which waits on it ([HiddenApps.trimAnswered]).
 */
interface AppMemoryPort {
    /** Sets the trim request, "<number> <HIDDEN|BACKGROUND> <compact: 0 or 1> <process>". */
    fun requestTrim(value: String)

    /**
     * Whether the framework sends a memory trim to an app the host hides although Android
     * shows its task (the activity manager's dsa-hidden-trim, which DSA's framework adds).
     * A framework without that change answers false.
     */
    fun hiddenTrimSupported(): Boolean = false

    /**
     * Tells the framework which apps the host hides, replacing those it was told before, so
     * that it sends them their trims. Returns whether it took them.
     */
    fun setHiddenApps(packages: Set<String>): Boolean = false

    /** Makes sure the activity manager compacts a process when asked. */
    fun start() = Unit

    companion object {
        /** Nothing to trim with: requests go nowhere. */
        val NONE = object : AppMemoryPort {
            override fun requestTrim(value: String) = Unit
        }
    }
}
