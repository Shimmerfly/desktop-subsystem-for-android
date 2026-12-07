# channel_link

How a guest HAL reaches `dsa-channeld`'s binder service, shared by the HALs that do:
`dsa-hwcomposer`, `dsa-bluetooth`, `dsa-gnss`, `dsa-power` and `dsa-health`. Each builds these
files, so a fix here reaches all of them.

The daemon can start after a HAL and can restart while it runs. A HAL never looks for it on a
timer and never looks it up at all. Two events move it:

1. **The service manager's registration notice**
   (`AServiceManager_registerForServiceNotifications`). It comes at once when the daemon's
   service is already registered, and again each time init starts the daemon and it registers.
   It hands over the daemon's binder, and the HAL subscribes to that binder.
2. **The daemon's death** (`AIBinder_linkToDeath`). The HAL lets go of the daemon it is
   subscribed to only when that daemon is dead. A restarted daemon can register before the old
   one's death notice arrives; the late notice then leaves the new subscription in place.

Each notice owns one reference to the binder. The HAL keeps only the one it is subscribed to
and lets the others go.

A daemon that refuses the subscription, or dies during it, is tried again at its next
registration. A process the service manager refuses to report to cannot find the service
either (both need SELinux's `find` on it), so the HAL says so once in its log and waits for
nothing.

The notice is the service manager calling the HAL back, so the HAL's SELinux domain needs, on
top of `find`, the service manager's binder `call` to it. The platform's policy gives that only
to the domains it names with `binder_use`, so a HAL whose domain it does not name gets the rule
from the image's policy (`dsa/guest/image/sepolicy/`), as the composer HAL's does in
`channeld.cil`. Without it the service manager's callback is refused and the HAL never hears of
the daemon.

| File | What it is |
|---|---|
| `channel_link.h`, `channel_link.cpp` | `ChannelLink`, the waiting and subscribing, without binder |
| `channel_client.h`, `channel_client.cpp` | `ChannelClient`, the binder side: the notice, the death, the daemon's calls |
| `tests/channel_link_test.cpp` | `ChannelLink` against fake daemons on a real thread |
| `test.sh` | Builds and runs those tests, and checks from the source what needs the NDK to run |

Each HAL's `CMakeLists.txt` builds `channel_client.cpp` with its own `LOG_TAG`, and
`channel_link.cpp`.

## Checking on a running guest

- `logcat -s dsa-hwcomposer dsa-gnss dsa-power dsa-health dsa-bluetooth` shows
  `waiting for the service manager to report ...`, then `subscribed to the control channel`.
- When `dsa-channeld` is killed (init starts it again), each HAL logs
  `the control channel daemon died; ...` and `subscribed to the control channel` again, without
  waiting a second.
