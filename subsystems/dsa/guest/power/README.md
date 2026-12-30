# guest/power

`dsa-power` serves the guest's power HAL (`android.hardware.power`, version 5), its health HAL
(`android.hardware.health`, version 3), its thermal HAL (`android.hardware.thermal`,
version 3) and its GNSS HAL (`android.hardware.gnss`, version 4, whose sources and README are in
`subsystems/dsa/guest/gnss`). They are one program because each process costs the host memory for as long as
Android runs. `dsa-fingerprint`, built beside it, is the fingerprint HAL
(`android.hardware.biometrics.fingerprint`, version 4). They replace Cuttlefish's example power
and thermal HALs and its made-up battery. Both programs reach the host through `dsa-channeld`'s binder service, with
the client the Bluetooth HAL shares (`subsystems/dsa/guest/channel_link/`): each subscribes each
time the service manager reports the daemon registered, and never looks for it on a timer.

## Power

Android's power manager sets power modes (an app launching, a game, low power, the display
off) and asks for short boosts when the user touches the screen. `dsa-power` sends each mode
change and each boost to the host as a `PowerHint`. The host keeps them and runs the guest's
processes to match: at full speed while a performance mode or a boost is on,
frugally while the display is off, the guest is in Doze or low power is on and no task
window is shown, and otherwise as any program. The host also boosts on its own for 1.5
seconds each time it passes a press, a release, a scroll or a key to the guest, since it
hears of the input before Android does. On Windows that is the priority class and the efficiency
mode of the kernel's process and of each guest process.

Only the modes and boosts the host acts on are reported as supported, so the framework sends
no others. Hint sessions are not offered: the host steers the guest as a whole,
not single guest threads. The modes that are on are sent again whenever the channel comes
back, and `dsa-channeld` tells a host that connects again.

## Health

The guest's battery is the host computer's. The host sends its power (`PowerState`) when the
guest connects and on each change; `dsa-channeld` keeps the latest and hands it to a listener
that subscribes later, so a restarted `dsa-power` knows it at once. A host without a battery,
and the time before the host has said, read as a full battery on AC power. Each change reaches
the battery service through its callback.

`dsa-power` is the guest's only source of the battery. Nothing else sets it: the battery
service's `battery set` command would stop the service from following the HAL until a
`battery reset`. The agent hears the same `PowerState` and follows only its battery saver, which
the health HAL has no way to turn on or off.

## Temperature

The host keeps itself cool and slows its processors itself, so the guest's temperatures never
change: 30.1 °C for the skin and 30.2 °C for the battery, with no throttling. They are the values
of the example HAL the image had before, so `PowerManager`'s thermal status and headroom answer
apps as they did.

## Fingerprint

The guest's one fingerprint sensor has one finger per user, and that finger is the host's owner
check (Windows Hello, Touch ID or the login password, polkit). DSA's agent enrols it once
Android's lock is the host's sign-in, with the gatekeeper token of the host's credential, and
Android removes it with the lock. An app's biometric prompt reaches the agent, which asks the
host; once the host's owner confirmed it is them, the host sends `FingerprintTouch`, and the HAL
answers the authentication BiometricService runs. The sensor never touches on its own and
never polls: an authentication waits for that message or for the framework to cancel it.

Its tokens are signed with KeyMint's shared HMAC key, so keys bound to biometric
authentication work. The HAL is a party of the shared secret keystore2 agrees at boot
(`ISharedSecret/fingerprint`) and derives the key as KeyMint does: CKDF over AES-256-CMAC of
the nonsecure KeyMint's key agreement key (32 zero bytes) under `KeymasterSharedMac`, over
every party's seed and nonce. An enrolment is taken only with a gatekeeper token signed with
that key, for a challenge the HAL gave. Each user's finger, their secure ID and the
authenticator ID keys are bound to live in `/data/vendor/dsa_fingerprint`.

The HAL agrees the key only at boot, as keystore2 negotiates only then: a HAL that restarted
answers with an error until the next boot.

## Building and testing

- `build.sh [scratch] [out]` fetches the pinned AIDL definitions, binder headers, BoringSSL
  headers and protobuf runtime (`fetch.sh`) and builds the two programs with the NDK.
- `test.sh` builds and runs the rules on the build machine: the messages against the protocol
  vectors, the battery for each host power, the modes and boosts taken, and the fingerprint
  HAL's shared HMAC key and tokens against values computed apart from it.
- `subsystems/dsa/guest/channel_link/test.sh` tests how they reach `dsa-channeld`, against fake daemons.

`make-image.py --power-hal <out>` installs them, with their init scripts, VINTF fragments and
labels (`hal_power_default`, `dsa_fingerprint`), declares the
fingerprint feature the image otherwise withdraws, labels `ISharedSecret/fingerprint` a shared
secret service, and removes Cuttlefish's power, health, thermal and GNSS HALs. `sepolicy/power.cil` makes
`hal_power_default` a server of the health, thermal and GNSS HALs too, lets both programs reach the daemon, lets the service manager tell them it is registered, makes the
fingerprint HAL a shared secret server, and keeps its folder to it.

## Checking on a running guest

- `logcat -s dsa-power` shows `serving android.hardware.health.IHealth/default`,
  `serving android.hardware.thermal.IThermal/default`,
  `serving android.hardware.power.IPower/default` and
  `serving android.hardware.gnss.IGnss/default`, then `subscribed to the control channel`.
- `dumpsys battery` shows the host's charge and whether it runs on AC power.
- The service's log on the host shows each change, with its UTC time and what caused it:
  `power: 2026-11-04T12:14:03.120Z running Android's processors at full speed (the user's
  input, a window shown; took 85 us)` on a click, and `as any program` once the boost ends.
