package io.github.thisisthepy.dsa.channel;
import io.github.thisisthepy.dsa.channel.IChannelListener;
@VintfStability
interface IChannel {
    // Sends one control frame (one encoded dsa.control.v1.Envelope) to the host.
    void send(in byte[] frame);
    // Frames from the host, and the task messages other guest clients send, go to
    // `listener` until its process dies.
    void subscribe(in IChannelListener listener);
    // One contact of the host's key map on the guest's key map touchscreen, an input device
    // of its own: `pointerId` names the contact, `action` is 0 down, 1 move, 2 up or
    // 3 cancel, and `x` and `y` are fractions of the display's width and height. Only the
    // agent may call it.
    void touch(int pointerId, int action, float x, float y);
}
