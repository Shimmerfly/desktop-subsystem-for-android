package io.github.thisisthepy.dsa.channel;
@VintfStability
interface IChannelListener {
    oneway void onFrame(in byte[] frame);
    // A system property the daemon watches for the agent now holds `value`: once for each
    // change, and once for each when the agent says it is connected. Only the agent is called.
    oneway void onProperty(String name, String value);
}
