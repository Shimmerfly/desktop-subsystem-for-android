//! The system properties whose changes the daemon passes on to the agent.
//!
//! The agent asks init's scripts to trim an app the user cannot see and to compile an app the
//! user opens (`dsa-app-memory.rc`), and each script answers in a property of its own when it
//! ends. The agent is a Java process: Android gives it no way to wait for a property to change
//! (`SystemProperties.addChangeCallback` hears only the framework's own broadcasts of a change,
//! which `setprop` in a script never makes), so it would have to read the answer on a clock.
//! The daemon, a native process, waits on each answer with bionic's `__system_property_wait`,
//! which wakes only when that property changes, and calls the agent's listener with the new
//! value ([`crate::router::Router::agent_property`]). An agent that connects hears the values
//! there are then, so an answer that came while it was away is not missed.
//!
//! Init gives each answer a value at boot (`dsa-app-memory.rc`), so the daemon waits on that
//! property alone from the start rather than on every property until a script first answers.

/// The answers the agent hears of: the trim script's and the compile script's.
pub const WATCHED: [&str; 2] = ["vendor.dsa.app.trim.done", "vendor.dsa.app.compile.done"];
